//! Regression tests for web a11y skip-walk reuse under idle/active `growth` stacks and
//! trailing animating `reflow_motion` siblings (`#9270`).

use super::*;

#[test]
fn growth_stack_and_trailing_dirty_sibling_skip_settled_reflow_prefix() {
    struct State {
        count: usize,
        tall_40: bool,
        tail_dx: f32,
        tail_rev: u64,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spring = rune_motion::Spring::new(0.2, 0.0);
        let mut table = col().key("table").w_full().reflow_motion(spring);
        for i in 0..s.count {
            let is_tail = i + 1 == s.count;
            let rev = if is_tail {
                s.tail_rev
            } else if i == 40 && s.tall_40 {
                1
            } else {
                0
            };
            let h = if i == 40 && s.tall_40 { 48.0 } else { 20.0 };
            let dx = if is_tail { s.tail_dx } else { 0.0 };
            table = table.child(memo(format!("row-{i}"), rev, move || {
                row()
                    .key(format!("r{i}"))
                    .role("row")
                    .w_full()
                    .h(h)
                    .offset(dx, 0.0)
                    .offset_motion(spring)
                    .reflow_motion(spring)
                    .child(
                        col()
                            .key("c0")
                            .role("cell")
                            .w(120.0)
                            .reflow_motion(spring)
                            .child(text(format!("R{i}C0")).reflow_motion(spring)),
                    )
                    .child(
                        col()
                            .key("c1")
                            .role("cell")
                            .w(120.0)
                            .reflow_motion(spring)
                            .child(text(format!("R{i}C1")).reflow_motion(spring)),
                    )
            }));
        }
        col().w_full().h_full().child(
            col()
                .key("pane")
                .w_full()
                .h_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("feed")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .child(table),
                ),
        )
    }
    let settle = |rt: &mut Runtime<State>| {
        for _ in 0..240 {
            if !rt.frame(0.05) {
                break;
            }
        }
        rt.frame(1.0 / 60.0);
    };

    let mut rt = Runtime::new(
        State {
            count: 240,
            tall_40: false,
            tail_dx: 0.0,
            tail_rev: 0,
        },
        view,
        (440.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    let (mut mirror, mut model) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "base").is_some());

    // 1. Scroll-only frame while the `growth` stack is idle takes the O(1) Stage 1 fast path.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("pane", 0.0, 80.0);
        false
    });
    rt.frame(0.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "idle-growth-scroll").is_some());
    let ws_scroll = mirror.tree_cache.last_stats();
    assert!(
        ws_scroll.nodes_visited == 0 && ws_scroll.items_reused >= 240 * 2,
        "idle growth stack blocked Stage 1 scroll fast path: {ws_scroll:?}"
    );

    // 2. Animate the tail row so `table`'s `child_desc` has `F_DESC_FORCE_DRAWN`; the 239 settled
    //    `reflow_motion` prefix rows still skip in a single O(1) prefix sibling run.
    rt.update(|s, _| {
        s.tail_dx = 16.0;
        s.tail_rev = 1;
    });
    rt.frame(1.0 / 60.0);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "tail-mid-1");
    rt.frame(1.0 / 60.0);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "tail-mid-2");
    let ws_mid = mirror.tree_cache.last_stats();
    assert!(
        ws_mid.items_reused >= 239 * 2,
        "prefix rows must stay reused: {ws_mid:?}"
    );
    assert!(
        ws_mid.probe_steps < 64 && ws_mid.nodes_visited < 48 && ws_mid.pose_steps < 48,
        "trailing dirty row must not walk settled prefix: {ws_mid:?}"
    );

    // 3. Append a new row (activating the `growth` stack): settled prefix rows still skip via
    //    `SkipFast` without descending into their cells or stepping their poses.
    settle(&mut rt);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "tail-settled");
    rt.update(|s, _| {
        s.count += 1;
        s.tail_dx = 0.0;
        s.tail_rev = 2;
    });
    rt.frame(1.0 / 60.0);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "append-row");
    let ws_app = mirror.tree_cache.last_stats();
    assert!(
        ws_app.items_reused >= 239 * 2,
        "append must reuse settled prefix rows: {ws_app:?}"
    );
    assert!(
        ws_app.nodes_visited < 48 && ws_app.pose_steps < 48,
        "append must stay O(dirty) in visited/posed nodes: {ws_app:?}"
    );

    // 4. Expanding a middle row inside the `growth` stack preserves exact geometry parity both
    //    mid-growth and once settled.
    settle(&mut rt);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "pre-grow");
    rt.update(|s, _| s.tall_40 = true);
    rt.frame(1.0 / 60.0);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "mid-grow");
    settle(&mut rt);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "post-grow");
}
