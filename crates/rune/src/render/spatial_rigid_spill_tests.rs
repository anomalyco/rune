//! Regression tests ensuring a spilled `SpatialKind::RigidTranslate` scope suppresses
//! layout-driven descendant `RigidTranslate` scopes for its cooldown instead of retrying
//! `build()` once per nested container (#14034).

#![forbid(unsafe_code)]

use rune_paint::Instance;
use rune_runtime::runtime::paint::spatial::{SpatialKind, with_spatial_nodes_enabled};

use super::cpu_boot::{self, Scene, Target};
use crate::{Color, Cx, El, Env, Live, Runtime, ScrollSpec, Spring, col, el, row};

const CLEAR: [f32; 4] = [0.04, 0.05, 0.07, 1.0];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node")
        .id
}

fn entry_kind_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<SpatialKind> {
    let id = node_id_of(rt, key);
    rt.core()
        .paint
        .spatial
        .entries
        .iter()
        .skip(1)
        .find_map(|e| (e.node_id == id).then_some(e.kind))
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let core = rt.core();
    let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), CLEAR)
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops());
    let sn = core.spatial_nodes();
    if !sn.is_empty() {
        scene = scene.spatial_nodes(sn);
    }
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn assert_instances_byte_eq<S: 'static>(a: &Runtime<S>, b: &Runtime<S>, label: &str) {
    let ba = bytemuck::cast_slice::<Instance, u8>(&a.core().instances);
    let bb = bytemuck::cast_slice::<Instance, u8>(&b.core().instances);
    assert_eq!(ba.len(), bb.len(), "{label}: instance byte count differs");
    assert_eq!(ba, bb, "{label}: instances are not byte-identical");
    assert_eq!(a.core().paint.seen, b.core().paint.seen, "{label}: seen differs");
    assert_eq!(a.core().hit.hits, b.core().hit.hits, "{label}: hits differ");
}

fn nested_mark(group_idx: usize, depth: usize, turned: bool) -> El {
    let leaf = el()
        .key("leaf")
        .size(20.0, 10.0)
        .shrink_by(0.0)
        .fill(rgb(0.25, 0.06 * (group_idx % 10) as f32 + 0.2, 0.85));
    let leaf = if turned { leaf.rotate(0.1) } else { leaf };
    (0..depth).fold(leaf, |child, d| {
        let pad = 2.0 * (d + 1) as f32;
        col()
            .key(format!("wrap_{d}"))
            .size(20.0 + pad, 10.0 + pad)
            .shrink_by(0.0)
            .padding(1.0)
            .child(child)
    })
}

#[test]
fn spilled_rigid_pane_with_nested_rotated_groups_retries_at_most_once() {
    struct State {
        drawer_h: Live<f32>,
        groups: usize,
        depth: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pane = row()
            .key("pane")
            .size(640.0, 120.0)
            .shrink_by(0.0)
            .gap(4.0)
            .children((0..s.groups).map(|g| nested_mark(g, s.depth, true).key(format!("g_{g}"))));
        let h = s.drawer_h.smooth(Spring::new(0.3, 0.0));
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.04, 0.05, 0.07))
            .child(el().key("top").w_full().grow(1.0).min_h(0.0).fill(rgb(0.1, 0.12, 0.15)))
            .child(col().key("drawer").w_full().shrink_by(0.0).clip_y().live_height(h).child(pane))
    }

    for (groups, depth) in [(1, 5), (4, 5), (8, 4), (12, 4)] {
        let mk = |en: bool| {
            with_spatial_nodes_enabled(en, || {
                let mut rt = Runtime::new(
                    State { drawer_h: Live::new(0.0), groups, depth },
                    view,
                    (640.0, 320.0),
                    Env::new(true, 2.0),
                );
                rt.set_system_reduced_motion(false);
                rt.set_spatial_nodes_enabled(en);
                if en {
                    rt.set_paint_keep_strict(true);
                }
                rt.frame(0.0);
                rt.frame(1.0 / 60.0);
                rt
            })
        };
        let (mut on, mut off) = (mk(true), mk(false));
        let drawer_id = node_id_of(&on, "drawer");
        let pane_id = node_id_of(&on, "pane");
        let mut saw_spill = false;

        for (phase, target) in [("open", 120.0_f32), ("close", 0.0_f32)] {
            for (en, rt) in [(true, &mut on), (false, &mut off)] {
                with_spatial_nodes_enabled(en, || {
                    rt.state.drawer_h.set(target);
                });
            }
            for frame in 0..32 {
                with_spatial_nodes_enabled(true, || on.frame(1.0 / 60.0));
                with_spatial_nodes_enabled(false, || off.frame(1.0 / 60.0));
                let label = format!("g={groups} d={depth} {phase} f={frame}");
                let sp = &on.core().paint.spatial;
                assert!(
                    sp.retry_count <= 1,
                    "{label}: expected at most 1 spatial retry, got {}",
                    sp.retry_count
                );
                if sp.retry_count == 1 {
                    saw_spill = true;
                }
                assert!(
                    sp.spilled_nodes
                        .iter()
                        .all(|s| (s.id == pane_id || s.id == drawer_id) && s.rigid_subtree),
                    "{label}: no descendant of pane should be recorded spilled, got {:?}",
                    sp.spilled_nodes
                );
                assert_eq!(on.paint_keep_mismatches(), 0, "{label}: paint_keep mismatch");
                assert_instances_byte_eq(&on, &off, &label);
            }
        }
        assert!(saw_spill, "g={groups} d={depth}: expected outer pane to spill at least once");
    }
}

#[test]
fn spilled_rigid_pane_reprobes_and_recovers_after_blocker_removed() {
    struct State {
        spacer_h: Live<f32>,
        turned: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pane = row()
            .key("pane")
            .size(200.0, 60.0)
            .shrink_by(0.0)
            .gap(4.0)
            .child(nested_mark(0, 4, s.turned).key("g0"))
            .child(nested_mark(1, 4, s.turned).key("g1"));
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.04, 0.05, 0.07))
            .child(el().key("spacer").w_full().shrink_by(0.0).live_height(&s.spacer_h))
            .child(pane)
    }

    let mk = |en: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new(
                State { spacer_h: Live::new(10.0), turned: true },
                view,
                (240.0, 200.0),
                Env::new(true, 1.0),
            );
            rt.set_spatial_nodes_enabled(en);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let (mut on, mut off) = (mk(true), mk(false));
    let pane_id = node_id_of(&on, "pane");

    // Shift by whole pixels while rotated: outer pane spills once and sets `rigid_subtree`.
    for (en, rt) in [(true, &mut on), (false, &mut off)] {
        with_spatial_nodes_enabled(en, || {
            rt.state.spacer_h.set(16.0);
            rt.frame(1.0 / 60.0);
        });
    }
    assert_eq!(on.core().paint.spatial.retry_count, 1);
    assert!(
        on.core()
            .paint
            .spatial
            .spilled_nodes
            .iter()
            .any(|s| s.id == pane_id && s.ttl > 0 && s.rigid_subtree)
    );

    // Remove the rotation immediately (without a turn-back spring) and step past the initial
    // 8-pass cooldown while moving the pane.
    for (en, rt) in [(true, &mut on), (false, &mut off)] {
        with_spatial_nodes_enabled(en, || {
            rt.update(|st, tx| {
                st.turned = false;
                tx.instant();
            });
        });
    }
    let mut recovered = false;
    for step in 0..12 {
        let h = 20.0 + (step as f32) * 4.0;
        for (en, rt) in [(true, &mut on), (false, &mut off)] {
            with_spatial_nodes_enabled(en, || {
                rt.state.spacer_h.set(h);
                rt.frame(1.0 / 60.0);
            });
        }
        assert_eq!(on.core().paint.spatial.retry_count, 0, "step {step}: unexpected retry");
        if entry_kind_of(&on, "pane") == Some(SpatialKind::RigidTranslate) {
            recovered = true;
            assert_eq!(
                render_cpu(&on, 240, 200),
                render_cpu(&off, 240, 200),
                "step {step}: recovered pane pixel mismatch"
            );
        }
    }
    assert!(recovered, "expected pane to re-open RigidTranslate after cooldown once un-rotated");
}

#[test]
fn spilled_rigid_pane_keeps_descendant_live_offset_scope_eligible() {
    struct State {
        spacer_h: Live<f32>,
        card_off: Live<[f32; 2]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = col()
            .key("card")
            .size(80.0, 60.0)
            .shrink_by(0.0)
            .live_offset(&s.card_off)
            .children((0..5).map(|i| {
                el().key(format!("r_{i}"))
                    .size(80.0, 10.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.2 + 0.1 * i as f32, 0.5, 0.7))
            }));
        let pane = row()
            .key("pane")
            .size(200.0, 80.0)
            .shrink_by(0.0)
            .gap(8.0)
            .child(nested_mark(0, 4, true).key("turned"))
            .child(card);
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.04, 0.05, 0.07))
            .child(el().key("spacer").w_full().shrink_by(0.0).live_height(&s.spacer_h))
            .child(pane)
    }

    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(
            State { spacer_h: Live::new(10.0), card_off: Live::new([0.0, 0.0]) },
            view,
            (240.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_spatial_nodes_enabled(true);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Spill `pane` via its nested rotated branch.
        rt.state.spacer_h.set(18.0);
        rt.frame(1.0 / 60.0);
        let pane_id = node_id_of(&rt, "pane");
        assert_eq!(rt.core().paint.spatial.retry_count, 1);
        assert!(rt.core().paint.spatial.is_spilled(pane_id));

        // While `pane` is still in cooldown, an offset-owned `live_offset` child can still open.
        rt.state.card_off.set([6.0, 4.0]);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().paint.spatial.is_spilled(pane_id));
        assert_eq!(entry_kind_of(&rt, "card"), Some(SpatialKind::RigidTranslate));
        assert_eq!(entry_kind_of(&rt, "turned"), None);
        assert_eq!(rt.core().paint.spatial.retry_count, 0);
    });
}

#[test]
fn spilled_scroll_scope_does_not_mark_rigid_subtree() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let body = col()
            .key("body")
            .w_full()
            .child(el().key("rot").size(40.0, 20.0).fill(rgb(0.8, 0.3, 0.2)).rotate(0.2))
            .child(el().key("tall").size(40.0, 400.0).fill(rgb(0.2, 0.4, 0.6)));
        col()
            .key("vp")
            .size(160.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(body)
    }

    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), view, (160.0, 120.0), Env::new(true, 1.0));
        rt.set_spatial_nodes_enabled(true);
        rt.frame(0.0);
        let vp_id = node_id_of(&rt, "vp");
        let entry = rt
            .core()
            .paint
            .spatial
            .spilled_nodes
            .iter()
            .find(|s| s.id == vp_id)
            .copied()
            .expect("scrollport should spill on rotated child");
        assert!(!entry.rigid_subtree, "Scroll spill must not set rigid_subtree");
    });
}
