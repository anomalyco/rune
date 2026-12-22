use super::*;
use crate::el::GrowthSpec;
use crate::growth::{StreamEdge, edge};

/// A stack whose streaming row grows from 40 to 400 pt and whose fold shuts from 600 to 40 pt,
/// under `edge`.
fn masks(edge: StreamEdge) -> (Vec<f32>, Vec<f32>) {
    fn view(s: &(bool, StreamEdge), _: &mut Cx<(bool, StreamEdge)>) -> El {
        let reply = el().key("reply").h(if s.0 { 400.0 } else { 40.0 }).w_full().streaming(true);
        let fold = el().key("fold").h(if s.0 { 40.0 } else { 600.0 }).w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0)).fold_feather(16.0);
        col().key("root").child(col().key("stack").growth(GrowthSpec { edge: s.1, ..GrowthSpec::default() }).children([fold, reply]))
    }
    let mut rt = Runtime::new((false, edge), view, (400.0, 1400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|s, _| s.0 = true);
    let at = |rt: &Runtime<(bool, StreamEdge)>, k: &str| rt.tree.find_slot(|n| n.named(k)).unwrap();
    (0..60).map(|_| {
        rt.frame(1.0 / 120.0);
        (rt.paint.row_mask_at(at(&rt, "reply")), rt.paint.row_mask_at(at(&rt, "fold")))
    }).unzip()
}

#[test]
fn an_overflowing_edge_leaves_only_streaming_rows_unclipped() {
    let (reply, fold) = masks(edge::FEATHER);
    assert!(reply.iter().any(|&m| m >= 0.0), "the feather clips a growing reply: {reply:?}");
    let (reply, fold_over) = masks(StreamEdge { overflow: true, ..edge::FEATHER });
    assert!(reply.iter().all(|&m| m < 0.0), "overflowing, the reply draws past its height: {reply:?}");
    assert_eq!(fold, fold_over, "a shutting fold clips as before");
    assert!(fold_over.iter().any(|&m| m >= 0.0), "and does clip: {fold_over:?}");
}

#[test]
fn growth_card_only_snaps_vertical_reflow_inside_a_growth_stack() {
    fn card(h: f32) -> El {
        el().key("card").w(200.0).h(h).fill(crate::Color::WHITE)
            .reflow_motion(rune_motion::Spring::new(0.20, 0.0))
            .growth_card(0.0, 20.0)
    }

    // Outside any `.growth(...)` stack: growing height springs smoothly rather than snapping.
    let mut standalone = Runtime::new(
        false,
        |tall: &bool, _: &mut Cx<bool>| col().w_full().child(card(if *tall { 120.0 } else { 40.0 })),
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    standalone.frame(0.0);
    standalone.update(|tall, _| *tall = true);
    standalone.frame(1.0 / 60.0);
    let h = standalone.presented("card").expect("standalone card").0[3];
    assert!(h > 40.5 && h < 100.0, "standalone growth_card should spring vertically instead of snapping (h={h})");
    for _ in 0..120 { standalone.frame(1.0 / 60.0); }
    assert!((standalone.presented("card").expect("settled card").0[3] - 120.0).abs() < 0.05);
    assert!(!standalone.animating);

    // Inside a `.growth(...)` stack: the card yields vertical reflow to its enclosing growth row
    // so the row's own `GrowTrack` owns vertical motion without a second vertical spring.
    let mut in_stack = Runtime::new(
        false,
        |tall: &bool, _: &mut Cx<bool>| {
            col().w_full().growth(GrowthSpec::default()).child(
                col().key("row").w_full().streaming(true).child(card(if *tall { 120.0 } else { 40.0 })),
            )
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    in_stack.frame(0.0);
    in_stack.update(|tall, _| *tall = true);
    in_stack.frame(1.0 / 60.0);
    let card_id = in_stack.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("card")).expect("in-stack card").id;
    let scene_h = in_stack.scene.presented(card_id).expect("card scene rect").rect.h;
    assert!((scene_h - 120.0).abs() < 0.05, "growth_card inside a growth stack should snap its scene height (scene_h={scene_h})");

    // Direct in-flow child of a `.growth(...)` stack: owns its own vertical `GrowTrack`, so its
    // layout scene height still snaps while `GrowTrack` carries the vertical reveal.
    let mut direct = Runtime::new(
        false,
        |tall: &bool, _: &mut Cx<bool>| {
            col().w_full().growth(GrowthSpec::default()).child(card(if *tall { 120.0 } else { 40.0 }))
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    direct.frame(0.0);
    direct.update(|tall, _| *tall = true);
    direct.frame(1.0 / 60.0);
    let direct_id = direct.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("card")).expect("direct card").id;
    let direct_scene_h = direct.scene.presented(direct_id).expect("direct card scene rect").rect.h;
    assert!((direct_scene_h - 120.0).abs() < 0.05, "direct in-flow growth_card should snap its scene height (scene_h={direct_scene_h})");

    // Out-of-flow `.absolute(...)` child directly under `.growth(...)` (and a card nested under
    // one): `apply_growth_stacks` creates no `GrowTrack`, so vertical reflow must still spring.
    for nested in [false, true] {
        let mut abs = Runtime::new(
            (false, nested),
            |s: &(bool, bool), _: &mut Cx<(bool, bool)>| {
                let c = card(if s.0 { 120.0 } else { 40.0 });
                let child = if s.1 { col().key("overlay").absolute(0.0, 0.0).child(c) } else { c.absolute(0.0, 0.0) };
                col().w_full().h_full().growth(GrowthSpec::default()).child(child)
            },
            (300.0, 300.0),
            Env::new(true, 1.0),
        );
        abs.frame(0.0);
        abs.update(|s, _| s.0 = true);
        abs.frame(1.0 / 60.0);
        let h = abs.presented("card").expect("out-of-flow card").0[3];
        assert!(h > 40.5 && h < 100.0, "out-of-flow growth_card (nested={nested}) should spring vertically instead of snapping (h={h})");
    }

    // Horizontal virtual list (`virtual_cols`) with `.growth(...)`: `!uses_growth_rows()` skips
    // vertical `GrowTrack`s, so a card inside an item must still spring vertically.
    let mut horiz = Runtime::new(
        false,
        |_: &bool, _: &mut Cx<bool>| {
            crate::el::row().key("strip").size(300.0, 200.0).scroll_x().child(
                crate::el::row()
                    .key("cols")
                    .h_full()
                    .growth(GrowthSpec::default())
                    .virtual_cols(
                        1,
                        200.0,
                        |_: &bool, i| std::borrow::Cow::Owned(format!("c{i}")),
                        |tall: &bool, _| col().w(200.0).child(card(if *tall { 120.0 } else { 40.0 })),
                    ),
            )
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    horiz.frame(0.0);
    horiz.update(|tall, _| *tall = true);
    horiz.frame(1.0 / 60.0);
    let horiz_h = horiz.presented("card").expect("horizontal virtual card").0[3];
    assert!(horiz_h > 40.5 && horiz_h < 100.0, "horizontal virtual_cols growth_card should spring vertically instead of snapping (h={horiz_h})");
}
