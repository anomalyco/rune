use super::{deferred_span_fast_copies, reset_deferred_span_fast_copies};
use crate::runtime::MRect;
use crate::{Cx, El, Env, Runtime, ScrollSpec, col, row, text};

#[test]
fn deferred_offscreen_rows_fast_copy_across_width_and_height_resize_and_scroll() {
    const ROWS: usize = 96;
    struct S {
        tick: u32,
        row_h: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let hdr = format!("tick-{}", s.tick);
        col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                    let label = if i == 0 {
                        hdr.clone()
                    } else {
                        format!("row-{i:03}")
                    };
                    let h = if i == 1 { s.row_h } else { 32.0 };
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(h)
                        .child(text(label))
                        .child(text("steady-col"))
                }))),
        )
    }

    let mut culled = Runtime::new(
        S { tick: 0, row_h: 32.0 },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut unculled = Runtime::new(
        S { tick: 0, row_h: 32.0 },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    unculled.core_mut().commit.eager_scroll_cull.disable_for_test = true;

    culled.frame(0.0);
    unculled.frame(0.0);

    #[cfg(not(feature = "baseline-taffy"))]
    assert!(
        culled.core().tree.nodes.iter().any(|n| n.deferred_offscreen()),
        "expected offscreen rows to be deferred on culled runtime"
    );

    // 1. Width resize + rebuild: deferred children reuse via plain_reuse (with DEFERRED_OFFSCREEN
    //    masked) and fast-copy through `copy_deferred_span_children` while keeping text layouts
    //    unmaterialized offscreen.
    for (step, w) in [(1u32, 740.0f32), (2u32, 520.0f32)] {
        reset_deferred_span_fast_copies();
        culled.set_viewport((w, 240.0), 1.0);
        unculled.set_viewport((w, 240.0), 1.0);
        culled.update(|s, tx| {
            s.tick = step;
            tx.instant();
        });
        unculled.update(|s, tx| {
            s.tick = step;
            tx.instant();
        });
        culled.frame(f64::from(step) / 60.0);
        unculled.frame(f64::from(step) / 60.0);

        #[cfg(not(feature = "baseline-taffy"))]
        assert!(
            deferred_span_fast_copies() > 0,
            "width resize step {step} must execute copy_deferred_span_children fast path"
        );

        for (cn, un) in culled
            .core()
            .tree
            .nodes
            .iter()
            .zip(unculled.core().tree.nodes.iter())
        {
            assert_eq!(cn.path, un.path);
            if cn.deferred_offscreen() {
                assert_eq!(cn.local, MRect::ZERO);
                assert!(
                    cn.text_layout().is_none(),
                    "deferred offscreen leaf {} must not materialize text layout",
                    cn.path
                );
                let p = &culled.core().tree.nodes[cn.parent().unwrap()];
                assert_eq!(cn.target, [p.target[0], p.target[1], p.target[0], p.target[1]]);
            } else {
                assert_eq!(cn.local, un.local, "local mismatch at {}", cn.path);
                assert_eq!(cn.target, un.target, "target mismatch at {}", cn.path);
            }
        }
    }

    // 2. Height change on an upper row shifts downstream rows' y origins (`target[1]` changes):
    //    every offscreen row still lands at bit-exact outer geometry and deferred children update
    //    their canonical target origin to the shifted parent.
    culled.update(|s, tx| {
        s.tick = 3;
        s.row_h = 48.0;
        tx.instant();
    });
    unculled.update(|s, tx| {
        s.tick = 3;
        s.row_h = 48.0;
        tx.instant();
    });
    culled.frame(3.0 / 60.0);
    unculled.frame(3.0 / 60.0);
    for (cn, un) in culled
        .core()
        .tree
        .nodes
        .iter()
        .zip(unculled.core().tree.nodes.iter())
    {
        if cn.deferred_offscreen() {
            assert_eq!(cn.local, MRect::ZERO);
            let p = &culled.core().tree.nodes[cn.parent().unwrap()];
            assert_eq!(cn.target, [p.target[0], p.target[1], p.target[0], p.target[1]]);
        } else {
            assert_eq!(cn.local, un.local, "shifted local mismatch at {}", cn.path);
            assert_eq!(cn.target, un.target, "shifted target mismatch at {}", cn.path);
        }
    }

    // 3. Scroll far down into previously deferred rows and verify exact layout & text materialization.
    let vp_id = culled
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("vp"))
        .unwrap()
        .id;
    let vp_id_u = unculled
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("vp"))
        .unwrap()
        .id;
    culled.core_mut().scroll.scrolls.entry(vp_id).or_default().offset = 2400.0;
    unculled.core_mut().scroll.scrolls.entry(vp_id_u).or_default().offset = 2400.0;
    culled.core_mut().materialize_eager_scroll_culls();
    culled.frame(4.0 / 60.0);
    unculled.frame(4.0 / 60.0);

    let r80_idx = culled
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("r80"))
        .unwrap();
    let r80_u_idx = unculled
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("r80"))
        .unwrap();
    for offset in 0..=2 {
        let cn = &culled.core().tree.nodes[r80_idx + offset];
        let un = &unculled.core().tree.nodes[r80_u_idx + offset];
        assert!(!cn.deferred_offscreen());
        assert_eq!(cn.local, un.local, "materialized local mismatch at {}", cn.path);
        assert_eq!(cn.target, un.target, "materialized target mismatch at {}", cn.path);
        assert_eq!(cn.text_layout().is_some(), un.text_layout().is_some());
    }
}