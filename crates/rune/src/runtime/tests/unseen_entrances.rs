use super::*;
use crate::el::ScrollSpec;
use crate::{Key, KeyEvent, Mods, TextEdit, TextStyle, text_input};
use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;

/// A 100 pt scroll over 40 rows; `n` odd lights every row.
fn lit(n: &u32, _cx: &mut Cx<u32>) -> El {
    let fill = if n % 2 == 1 { Color::WHITE } else { Color::TRANSPARENT };
    let rows = (0..40).map(|i| col().key(format!("r{i}")).w_full().h(40.0).fill(fill));
    col().w_full().h_full().child(col().key("scroll").w_full().h(100.0).scroll(ScrollSpec { stick_bottom: false }).child(col().children(rows)))
}

#[test]
fn colours_out_of_sight_land_at_once() {
    let mut rt = Runtime::new(0u32, lit, (300.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    rt.update(|n, _| *n = 1);
    rt.frame(1.0 / 120.0);
    let fading = |rt: &Runtime<u32>, key: &str| {
        let id = rt.tree.nodes.iter().find(|n| n.named(key)).unwrap().id;
        rt.scene.store().is_animating(id, P_FILL)
    };
    assert!(fading(&rt, "r0"), "a row in sight fades its fill");
    assert!(!fading(&rt, "r30"), "a row out of sight lands it");
}

/// A 100 pt scroll over 40 rows, each with a digit; `n` ticks every row's digit.
fn ticking(n: &u32, _cx: &mut Cx<u32>) -> El {
    let rows = (0..40).map(|i| {
        let digit = el().key(format!("d{i}-{n}")).size(10.0, 10.0).fill(Color::WHITE).transition(Transition::opacity());
        col().key(format!("r{i}")).w_full().h(40.0).child(digit)
    });
    col().w_full().h_full().child(col().key("scroll").w_full().h(100.0).scroll(ScrollSpec { stick_bottom: false }).child(col().children(rows)))
}

#[test]
fn what_mounts_out_of_sight_enters_at_once() {
    let mut rt = Runtime::new(0u32, ticking, (300.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    rt.update(|n, _| *n = 1);
    rt.frame(1.0 / 120.0);
    let opacity = |key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.opacity);
    assert!(opacity("d0-1").is_some_and(|o| o < 1.0), "a digit in sight fades in: {:?}", opacity("d0-1"));
    assert_eq!(opacity("d30-1"), Some(1.0), "a digit out of sight lands at once");
    assert_eq!(opacity("d30-0"), None, "and the one it replaced goes at once");
}

#[test]
fn typing_beside_mounted_scroll_list_avoids_per_offscreen_built_matches_scans() {
    struct App {
        edit: TextEdit,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut vp = col()
            .key("vp")
            .w_full()
            .h(120.0)
            .shrink_by(0.0)
            .scroll(ScrollSpec { stick_bottom: false });
        // Vary a non-layout visual property on edit so the offscreen rows are not folded into
        // `CleanApplySpan`s and `unseen_before_and_after` cannot take its clean-span early return.
        let leaf_fill = if s.edit.text.len() % 2 == 0 {
            Color::WHITE
        } else {
            Color::BLACK
        };
        for i in 0..128 {
            vp = vp.child(
                col()
                    .key(format!("row-{i}"))
                    .w_full()
                    .h(40.0)
                    .shrink_by(0.0)
                    .child(el().key(format!("leaf-{i}")).size(10.0, 10.0).fill(leaf_fill)),
            );
        }
        col()
            .w_full()
            .h_full()
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("composer")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut App| &mut s.edit),
            )
            .child(
                el().key("caret-badge")
                    .size(4.0, 4.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity())
                    .enter_in_instant(),
            )
            .child(vp)
    }

    with_spatial_nodes_enabled(true, || {
        let mut edit = TextEdit::new("");
        edit.focused = true;
        let mut rt = Runtime::new(App { edit }, view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 120.0);

        let offscreen_unseen = {
            let core = rt.core_mut();
            assert!(core.tree.built, "tree must be built before typing");
            assert!(core.paint.spatial.is_active(), "scroll viewport must open a spatial scope");
            let mut count = 0usize;
            for i in 0..core.tree.nodes.len() {
                if !core.paint.seen()[i] {
                    if let Some(slot) = core.paint.spatial.cur_node_sid.get_mut(i) {
                        *slot = 0;
                    }
                    count += 1;
                }
            }
            count
        };
        assert!(offscreen_unseen >= 100, "expected >= 100 offscreen unseen nodes, got {offscreen_unseen}");

        let sweeps_before = rt.core().commit.unseen_sweep_runs();
        let scans_before = rt.core().tree.built_matches_scans();
        let gen_before = rt.core().tree.nodes_gen();

        rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
        rt.frame(1.0 / 120.0);

        assert_eq!(rt.state.edit.text, "a");
        let sweeps_delta = rt.core().commit.unseen_sweep_runs() - sweeps_before;
        let scans_delta = rt.core().tree.built_matches_scans().wrapping_sub(scans_before);
        let gen_delta = rt.core().tree.nodes_gen().wrapping_sub(gen_before);
        assert_eq!(sweeps_delta, 1, "unseen_before_and_after must run once on the typing frame");
        assert!(gen_delta >= 1 && gen_delta <= 4, "unexpected nodes_gen delta: {gen_delta}");
        // One full comparison per bumped generation (unseen sweep after `sync_requested_focus`
        // plus post-`finalize_apply` interaction check), never once per offscreen descendant.
        assert!(
            scans_delta >= 1 && scans_delta <= gen_delta as u32 && scans_delta <= 3,
            "built_matches rescanned across offscreen nodes: scans_delta={scans_delta}, gen_delta={gen_delta}, offscreen_unseen={offscreen_unseen}",
        );
    });
}

#[test]
fn fallback_spatial_offset_tracks_built_matches_invalidation_across_reorders() {
    fn rows_view(_: &(), _: &mut Cx<()>) -> El {
        let mut vp = col()
            .key("vp")
            .w(240.0)
            .h(120.0)
            .shrink_by(0.0)
            .scroll(ScrollSpec { stick_bottom: false });
        for i in 0..32 {
            vp = vp.child(
                el().key(format!("row-{i}"))
                    .w_full()
                    .h(40.0)
                    .shrink_by(0.0)
                    .fill(Color::WHITE),
            );
        }
        col().w_full().h_full().child(vp)
    }

    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), rows_view, (240.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 320.0));
        rt.frame(1.0 / 120.0);
        rt.frame(1.0 / 120.0);

        let index_of = |rt: &Runtime<()>, key: &str| {
            rt.core().tree.nodes.iter().position(|n| n.named(key)).unwrap()
        };
        let vp_idx = index_of(&rt, "vp");
        let vp_id = rt.core().tree.nodes[vp_idx].id;
        let row_1 = index_of(&rt, "row-1");
        let row_2 = index_of(&rt, "row-2");
        assert!((rt.core().scroll.scrolls[&vp_id].offset - 320.0).abs() < 1e-3);

        {
            let core = rt.core_mut();
            for i in [row_1, row_2] {
                if let Some(slot) = core.paint.spatial.cur_node_sid.get_mut(i) {
                    *slot = 0;
                }
            }
        }
        {
            let core = rt.core();
            assert!(core.tree.built);
            assert!(!core.paint.spatial.frame_enabled);
            assert!(core.paint.spatial.is_active());
            assert!(!core.paint.seen()[row_1]);
            assert!(!core.paint.seen()[row_2]);
            assert_eq!(core.paint.spatial.cur_sid_of(row_1), 0);
            assert_eq!(core.paint.spatial.cur_sid_of(row_2), 0);
        }

        let d = rt.core().paint.drawn[row_1];
        let base_rect = [d[0], d[1], d[0] + d[2], d[1] + d[3]];
        let expected_shifted = [base_rect[0], base_rect[1] - 320.0, base_rect[2], base_rect[3] - 320.0];
        let assert_rect_eq = |got: [f32; 4], want: [f32; 4], label: &str| {
            for k in 0..4 {
                assert!((got[k] - want[k]).abs() < 1e-3, "{label}: got {got:?}, want {want:?}");
            }
        };

        let scans0 = rt.core().tree.built_matches_scans();
        assert_rect_eq(rt.core().offset_rect_for_presented(row_1, base_rect), expected_shifted, "baseline");
        assert_eq!(rt.core().tree.built_matches_scans(), scans0);

        let swap_rows = |rt: &mut Runtime<()>| {
            let core = rt.core_mut();
            let hi = row_1.max(row_2);
            core.tree.nodes.swap(row_1, row_2);
            core.tree.root_origins.swap(row_1, row_2);
            core.paint.drawn.swap(row_1, row_2);
            core.paint.inh_scratch.swap(row_1, row_2);
            if core.paint.drawn_scale.len() > hi {
                core.paint.drawn_scale.swap(row_1, row_2);
            }
            if core.paint.spatial.cur_node_sid.len() > hi {
                core.paint.spatial.cur_node_sid.swap(row_1, row_2);
            }
            let seen_1 = core.paint.seen[row_1];
            let seen_2 = core.paint.seen[row_2];
            core.paint.seen.set(row_1, seen_2);
            core.paint.seen.set(row_2, seen_1);
            core.tree.nodes_replaced();
        };

        swap_rows(&mut rt);
        let scans1 = rt.core().tree.built_matches_scans();
        assert!(!rt.core().tree.built_matches());
        assert_rect_eq(rt.core().offset_rect_for_presented(row_1, base_rect), base_rect, "reordered row-1");
        assert_rect_eq(rt.core().offset_rect_for_presented(row_2, base_rect), base_rect, "reordered row-2");
        assert!(!rt.core().tree.built_matches());
        assert_eq!(rt.core().tree.built_matches_scans(), scans1 + 1);

        swap_rows(&mut rt);
        let scans2 = rt.core().tree.built_matches_scans();
        assert_rect_eq(rt.core().offset_rect_for_presented(row_1, base_rect), expected_shifted, "restored row-1");
        assert!(rt.core().tree.built_matches());
        assert_rect_eq(rt.core().offset_rect_for_presented(row_2, base_rect), expected_shifted, "restored row-2");
        assert_eq!(rt.core().tree.built_matches_scans(), scans2 + 1);
    });
}
