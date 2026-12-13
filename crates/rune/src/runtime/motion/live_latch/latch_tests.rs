use std::time::Duration;

use super::*;
use crate::{Color, Cx, El, Env, Live, Runtime, Tween, col, el, memo, text};

#[test]
fn clean_memo_reused_live_node_preserves_shared_cold_and_rare_cow() {
    struct State {
        tick: u32,
        steady_op: Live<f32>,
        sibling_op: Live<f32>,
        flat_tween: Tween<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let steady_op = s.steady_op.clone();
        let flat_tween = s.flat_tween.clone();
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(memo("steady-memo", 0u32, move || {
                col()
                    .key("steady-memo")
                    .child(
                        el().key("steady-live")
                            .size(40.0, 20.0)
                            .fill(Color::WHITE)
                            .live_opacity(&steady_op),
                    )
                    .child(
                        el().key("flat-tween")
                            .size(40.0, 20.0)
                            .fill(Color::WHITE)
                            .live_opacity(&flat_tween),
                    )
            }))
            .child(
                el().key("sibling-live")
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .live_opacity(&s.sibling_op),
            )
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let steady_op = Live::new(0.8_f32);
    let sibling_op = Live::new(1.0_f32);
    let flat_tween = Tween::linear(0.5_f32, 0.5_f32, Duration::from_secs(2));
    let mut rt = Runtime::new(
        State {
            tick: 0,
            steady_op: steady_op.clone(),
            sibling_op: sibling_op.clone(),
            flat_tween,
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Trigger a commit on the sibling so `steady-memo` is reused from MemoCache.
    let builds0 = rt.commit.memo_builds();
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_builds(), builds0, "steady-memo must be reused");

    let steady_idx = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("steady-live"))
        .unwrap();
    let tween_idx = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("flat-tween"))
        .unwrap();

    // Hold shared clones of `NodeCold` and `NodeRare` (modeling shared memo/parked ownership) so
    // any unconditional `get_mut_if_some()` would trigger `Rc::make_mut` and drop strong_count to 1.
    let steady_cold_shared = rt.tree.nodes[steady_idx].cold.extra().unwrap().cold.clone();
    let steady_rare_shared = rt.tree.nodes[steady_idx].cold.get().unwrap().rare.clone();
    let tween_cold_shared = rt.tree.nodes[tween_idx].cold.extra().unwrap().cold.clone();
    let tween_rare_shared = rt.tree.nodes[tween_idx].cold.get().unwrap().rare.clone();
    assert_eq!(steady_cold_shared.strong_count(), 2);
    assert_eq!(steady_rare_shared.strong_count(), 2);
    assert_eq!(tween_cold_shared.strong_count(), 2);
    assert_eq!(tween_rare_shared.strong_count(), 2);

    // Wake `latch_live` repeatedly via the sibling binding while `steady-live` is unchanged.
    for v in [0.9_f32, 0.7, 0.6, 0.5] {
        sibling_op.set(v);
        rt.frame(1.0 / 60.0);
    }

    let steady_node = &rt.tree.nodes[steady_idx];
    let tween_node = &rt.tree.nodes[tween_idx];
    assert_eq!(
        steady_cold_shared.strong_count(),
        2,
        "clean live node must not CoW-clone NodeCold during latch_live"
    );
    assert_eq!(
        steady_rare_shared.strong_count(),
        2,
        "clean live node must not CoW-clone NodeRare during latch_live"
    );
    assert!(crate::cold::Cold::ptr_eq(
        &steady_node.cold.extra().unwrap().cold,
        &steady_cold_shared
    ));
    assert!(crate::cold::Cold::ptr_eq(
        &steady_node.cold.get().unwrap().rare,
        &steady_rare_shared
    ));
    assert_eq!(
        tween_cold_shared.strong_count(),
        2,
        "active flat tween with unchanged value must not CoW-clone NodeCold"
    );
    assert_eq!(
        tween_rare_shared.strong_count(),
        2,
        "active flat tween with unchanged value must not CoW-clone NodeRare"
    );
    assert!(crate::cold::Cold::ptr_eq(
        &tween_node.cold.extra().unwrap().cold,
        &tween_cold_shared
    ));
    assert!(crate::cold::Cold::ptr_eq(
        &tween_node.cold.get().unwrap().rare,
        &tween_rare_shared
    ));

    // Publishing an actual change to `steady_op` still latches into Scene cleanly.
    let steady_id = steady_node.id;
    steady_op.set(0.25_f32);
    rt.frame(1.0 / 60.0);
    let latched = rt.core().scene.get(steady_id, prop::OPACITY).unwrap();
    assert!(
        (latched - 0.25).abs() < 1e-4,
        "changed live binding must still latch into scene (got {latched})"
    );
}
