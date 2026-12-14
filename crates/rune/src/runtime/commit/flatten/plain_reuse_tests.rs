//! Parity and coalescing tests for plain same-slot sibling `ReusedSpan` coalescing,
//! preserved `inset_idx`, same-topology `NodeIndex` reuse, and RTL fail-closed placement.

use super::*;
use crate::{Color, Cx, Direction, El, Env, Runtime, ScrollSpec, TextStyle, col, row, text};

fn assert_instances_bit_identical(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(
            ia.rect.map(f32::to_bits),
            ib.rect.map(f32::to_bits),
            "{label}[{idx}].rect"
        );
        assert_eq!(
            ia.radii.map(f32::to_bits),
            ib.radii.map(f32::to_bits),
            "{label}[{idx}].radii"
        );
        assert_eq!(
            ia.fill.map(f32::to_bits),
            ib.fill.map(f32::to_bits),
            "{label}[{idx}].fill"
        );
        assert_eq!(
            ia.border.map(f32::to_bits),
            ib.border.map(f32::to_bits),
            "{label}[{idx}].border"
        );
        assert_eq!(
            ia.params.map(f32::to_bits),
            ib.params.map(f32::to_bits),
            "{label}[{idx}].params"
        );
        assert_eq!(
            ia.uv.map(f32::to_bits),
            ib.uv.map(f32::to_bits),
            "{label}[{idx}].uv"
        );
        assert_eq!(
            ia.clip.map(f32::to_bits),
            ib.clip.map(f32::to_bits),
            "{label}[{idx}].clip"
        );
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
    }
}

fn assert_full_parity<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_instances_bit_identical(rt.instances(), fresh.instances(), label);
    assert_eq!(
        rt.a11y_json(),
        fresh.a11y_json(),
        "{label}: a11y_json mismatch"
    );
    let a = rt.core();
    let b = fresh.core();
    assert_eq!(
        a.tree.nodes.len(),
        b.tree.nodes.len(),
        "{label}: node count mismatch"
    );
    for (idx, (na, nb)) in a.tree.nodes.iter().zip(&b.tree.nodes).enumerate() {
        assert_eq!(na.path, nb.path, "{label}: path mismatch at {idx}");
        assert_eq!(
            na.local.x.to_bits(),
            nb.local.x.to_bits(),
            "{label}: local.x mismatch at {}",
            na.path
        );
        assert_eq!(
            na.local.y.to_bits(),
            nb.local.y.to_bits(),
            "{label}: local.y mismatch at {}",
            na.path
        );
        assert_eq!(
            na.local.w.to_bits(),
            nb.local.w.to_bits(),
            "{label}: local.w mismatch at {}",
            na.path
        );
        assert_eq!(
            na.local.h.to_bits(),
            nb.local.h.to_bits(),
            "{label}: local.h mismatch at {}",
            na.path
        );
        assert_eq!(
            na.target.map(f32::to_bits),
            nb.target.map(f32::to_bits),
            "{label}: target mismatch at {}",
            na.path
        );
        assert_eq!(
            a.tree.tables.node_inset(na).map(f32::to_bits),
            b.tree.tables.node_inset(nb).map(f32::to_bits),
            "{label}: inset mismatch at {}",
            na.path
        );
        let pa = a.scene.presented(na.id).expect("presented node in rt");
        let pb = b.scene.presented(nb.id).expect("presented node in fresh");
        assert_eq!(
            [pa.rect.x, pa.rect.y, pa.rect.w, pa.rect.h].map(f32::to_bits),
            [pb.rect.x, pb.rect.y, pb.rect.w, pb.rect.h].map(f32::to_bits),
            "{label}: scene rect mismatch at {}",
            na.path
        );
    }
    assert_eq!(
        a.paint.drawn.len(),
        b.paint.drawn.len(),
        "{label}: drawn len mismatch"
    );
    for (idx, (da, db)) in a.paint.drawn.iter().zip(&b.paint.drawn).enumerate() {
        assert_eq!(
            da.map(f32::to_bits),
            db.map(f32::to_bits),
            "{label}: drawn rect mismatch at {idx}"
        );
    }
    assert_eq!(
        a.hit.hits.len(),
        b.hit.hits.len(),
        "{label}: hit len mismatch"
    );
    for (idx, ((ida, ra), (idb, rb))) in a.hit.hits.iter().zip(&b.hit.hits).enumerate() {
        let pa = a
            .tree
            .node_index
            .get(ida)
            .map(|&i| a.tree.nodes[i].path.as_str());
        let pb = b
            .tree
            .node_index
            .get(idb)
            .map(|&i| b.tree.nodes[i].path.as_str());
        assert_eq!(pa, pb, "{label}: hit target path mismatch at {idx}");
        assert_eq!(
            ra.map(f32::to_bits),
            rb.map(f32::to_bits),
            "{label}: hit rect mismatch at {idx}"
        );
    }
}

#[test]
fn virtual_grid_coalesces_sibling_reused_spans_and_matches_fresh_parity() {
    #[derive(Clone)]
    struct State {
        active: usize,
        custom_text: Option<(usize, &'static str)>,
        custom_h: Option<(usize, f32)>,
        custom_pad: Option<(usize, f32)>,
    }

    fn view(_s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        col()
            .key("vp")
            .w_full()
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("vgrid")
                    .w_full()
                    .gap(4.0)
                    .virtual_grid_cols(6)
                    .virtual_grid(
                        120,
                        (96.0, 32.0),
                        |_: &State, i| format!("cell-{i}").into(),
                        move |s: &State, i| {
                            let fill = if i == s.active {
                                Color {
                                    r: 0.85,
                                    g: 0.25,
                                    b: 0.2,
                                    a: 1.0,
                                }
                            } else {
                                Color {
                                    r: 0.14,
                                    g: 0.16,
                                    b: 0.2,
                                    a: 1.0,
                                }
                            };
                            let h = s
                                .custom_h
                                .filter(|&(idx, _)| idx == i)
                                .map_or(32.0, |(_, h)| h);
                            let pad = s
                                .custom_pad
                                .filter(|&(idx, _)| idx == i)
                                .map_or(4.0, |(_, p)| p);
                            let label = s
                                .custom_text
                                .filter(|&(idx, _)| idx == i)
                                .map(|(_, t)| t.to_owned())
                                .unwrap_or_else(|| format!("Cell {i}"));
                            row()
                                .size(96.0, h)
                                .padding(pad)
                                .fill(fill)
                                .border(
                                    1.0,
                                    Color {
                                        r: 0.28,
                                        g: 0.3,
                                        b: 0.36,
                                        a: 1.0,
                                    },
                                )
                                .child(text(label).font(font).color(Color::WHITE).truncate())
                        },
                    ),
            )
    }

    let env = Env::new(true, 2.0);
    let init = State {
        active: 0,
        custom_text: None,
        custom_h: None,
        custom_pad: None,
    };
    let mut rt = Runtime::new(init, view, (640.0, 800.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    // Mid-grid color mutation: 118+ untouched cells reuse and coalesce into contiguous sibling spans.
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.active = 60;
    });
    rt.frame(1.0 / 60.0);
    let hits = plain_slot_reuse_hits();
    let merges = plain_slot_coalesced_merges();
    assert!(hits >= 100, "expected >= 100 reused grid cells, got {hits}");
    assert!(
        merges + 4 >= hits,
        "expected contiguous sibling coalescing to collapse {hits} cells into <= 4 spans (merges={merges})"
    );
    assert_eq!(rt.core().paint.keep.check_mismatches, 0);

    let mut fresh = Runtime::new(rt.state.clone(), view, (640.0, 800.0), env);
    fresh.frame(0.0);
    assert_full_parity(&rt, &fresh, "grid-color-mutation");

    // Mutate mid-grid text, size, padding, then resize parent viewport.
    rt.update(|s, tx| {
        tx.instant();
        s.custom_text = Some((61, "UPDATED LONG LABEL 61"));
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.core().paint.keep.check_mismatches, 0);
    let mut fresh_txt = Runtime::new(rt.state.clone(), view, (640.0, 800.0), env);
    fresh_txt.frame(0.0);
    assert_full_parity(&rt, &fresh_txt, "grid-text-mutation");

    rt.update(|s, tx| {
        tx.instant();
        s.custom_h = Some((62, 48.0));
        s.custom_pad = Some((62, 8.0));
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.core().paint.keep.check_mismatches, 0);
    let mut fresh_sz = Runtime::new(rt.state.clone(), view, (640.0, 800.0), env);
    fresh_sz.frame(0.0);
    assert_full_parity(&rt, &fresh_sz, "grid-size-pad-mutation");

    rt.set_viewport((420.0, 360.0), 2.0);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.core().paint.keep.check_mismatches, 0);
    let mut fresh_rsz = Runtime::new(rt.state.clone(), view, (420.0, 360.0), env);
    fresh_rsz.frame(0.0);
    assert_full_parity(&rt, &fresh_rsz, "grid-parent-resize");
}

#[test]
fn rtl_grid_parent_fails_closed_and_matches_fresh_parity() {
    #[derive(Clone)]
    struct State {
        active: usize,
        width: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        row()
            .key("rtl-grid")
            .dir(Direction::Rtl)
            .w(s.width)
            .gap(4.0)
            .children((0..24).map(|i| {
                let fill = if i == s.active {
                    Color {
                        r: 0.9,
                        g: 0.2,
                        b: 0.2,
                        a: 1.0,
                    }
                } else {
                    Color {
                        r: 0.2,
                        g: 0.2,
                        b: 0.25,
                        a: 1.0,
                    }
                };
                row()
                    .key(format!("c-{i}"))
                    .size(40.0, 24.0)
                    .padding(3.0)
                    .fill(fill)
                    .child(text(format!("{i}")).font(font).color(Color::WHITE))
            }))
    }

    let env = Env::new(true, 2.0);
    let mut rt = Runtime::new(
        State {
            active: 0,
            width: 640.0,
        },
        view,
        (640.0, 200.0),
        env,
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.active = 10;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        plain_slot_reuse_hits(),
        0,
        "RTL parent must fail closed on plain_reuse and sibling placement"
    );
    assert_eq!(rt.core().paint.keep.check_mismatches, 0);

    let mut fresh = Runtime::new(rt.state.clone(), view, (640.0, 200.0), env);
    fresh.frame(0.0);
    assert_full_parity(&rt, &fresh, "rtl-mutation");

    rt.update(|s, tx| {
        tx.instant();
        s.width = 480.0;
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.core().paint.keep.check_mismatches, 0);
    let mut fresh_w = Runtime::new(rt.state.clone(), view, (640.0, 200.0), env);
    fresh_w.frame(0.0);
    assert_full_parity(&rt, &fresh_w, "rtl-resize");
}

#[test]
fn non_virtual_padded_siblings_coalesce_and_preserve_inset_across_resize() {
    #[derive(Clone)]
    struct State {
        active: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(13.0, 400.0);
        col()
            .key("list")
            .w_full()
            .gap(2.0)
            .children((0..32).map(|i| {
                let fill = if i == s.active {
                    Color {
                        r: 0.3,
                        g: 0.5,
                        b: 0.9,
                        a: 1.0,
                    }
                } else {
                    Color {
                        r: 0.12,
                        g: 0.14,
                        b: 0.18,
                        a: 1.0,
                    }
                };
                row()
                    .key(format!("r-{i}"))
                    .w_full()
                    .h(26.0)
                    .px(10.0)
                    .py(4.0)
                    .fill(fill)
                    .child(
                        text(format!("Padded coalesced row label number {i}"))
                            .font(font)
                            .color(Color::WHITE)
                            .w_full()
                            .truncate(),
                    )
            }))
    }

    let env = Env::new(true, 1.5);
    let mut rt = Runtime::new(State { active: 0 }, view, (420.0, 400.0), env);
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.active = 15;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(plain_slot_reuse_hits(), 30, "30 untouched rows must reuse");
    assert_eq!(
        plain_slot_coalesced_merges(),
        28,
        "30 reused rows around 2 mutated rows must coalesce into 2 spans"
    );
    let mut fresh = Runtime::new(rt.state.clone(), view, (420.0, 400.0), env);
    fresh.frame(0.0);
    assert_full_parity(&rt, &fresh, "non-virtual-coalesced-inset");

    // Narrow viewport so truncated labels actually elide and insets re-resolve cleanly.
    rt.set_viewport((140.0, 400.0), 1.5);
    rt.frame(2.0 / 60.0);
    let mut fresh_narrow = Runtime::new(rt.state.clone(), view, (140.0, 400.0), env);
    fresh_narrow.frame(0.0);
    assert_full_parity(&rt, &fresh_narrow, "non-virtual-narrow-elide");
}

#[test]
fn clean_apply_spans_checks_resting_and_replaced_view_on_later_coalesced_siblings() {
    #[derive(Clone)]
    struct State {
        active: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        col()
            .key("list")
            .w_full()
            .gap(2.0)
            .children((0..6).map(|i| {
                let fill = if i == s.active {
                    Color {
                        r: 0.85,
                        g: 0.25,
                        b: 0.2,
                        a: 1.0,
                    }
                } else {
                    Color {
                        r: 0.14,
                        g: 0.16,
                        b: 0.2,
                        a: 1.0,
                    }
                };
                row()
                    .key(format!("s-{i}"))
                    .w_full()
                    .h(24.0)
                    .fill(fill)
                    .child(text(format!("S{i}")).font(font).color(Color::WHITE))
            }))
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { active: 0 }, view, (300.0, 240.0), env);
    rt.frame(0.0);

    // Locate siblings s-1..=s-5 and construct a coalesced multi-sibling ReusedSpan covering them.
    let core = rt.core_mut();
    let s1 = core
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("s-1"))
        .unwrap();
    let s3 = core
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("s-3"))
        .unwrap();
    let span_len = core.tree.nodes.len() - s1;
    let coalesced = [memo_reuse::ReusedSpan {
        new_start: s1,
        old_start: s1,
        len: span_len,
        same_path: true,
        moved: true,
    }];
    let nodes: Vec<Node> = core.tree.nodes.clone();
    let empty_live = crate::runtime::HashMap::default();

    // Perturb later coalesced sibling `s-3`'s resting Scene frame without changing `local`:
    // `clean_apply_spans` must NOT skip `s-3` even though `s-1` (span root) is resting.
    let s3_id = core.tree.nodes[s3].id;
    let shifted = crate::runtime::MRect::new(
        core.tree.nodes[s3].local.x + 12.0,
        core.tree.nodes[s3].local.y,
        core.tree.nodes[s3].local.w,
        core.tree.nodes[s3].local.h,
    );
    core.scene.set(s3_id, rune_motion::prop::FRAME, shifted);

    let mut out = Vec::new();
    core.commit.clean_apply_spans(
        &core.tree,
        &core.scene,
        &core.motion,
        &empty_live,
        &nodes,
        &coalesced,
        true,
        |_| 0.0,
        &mut out,
    );
    assert!(
        !memo_reuse::is_in_clean_spans(&out, s3),
        "later coalesced sibling with non-resting Scene frame must NOT be skipped"
    );
    assert!(
        memo_reuse::is_in_clean_spans(&out, s1),
        "resting first sibling in coalesced span must remain clean"
    );

    // Also verify `VirtualList::replaced_view()` blocks EVERY coalesced sibling root (not only `s-1`).
    core.scene
        .set(s3_id, rune_motion::prop::FRAME, core.tree.nodes[s3].local);
    let list_idx = core
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("list"))
        .unwrap();
    let list_path = core.tree.nodes[list_idx].path.as_str().to_owned();
    let mut nodes_v = nodes;
    nodes_v[list_idx]
        .flags
        .set(types::NodeFlags::VIRTUAL_LIST, true);
    let mut vl = crate::el::virtual_list::VirtualList::default();
    vl.set_keys_deduping(vec!["old-0".into(), "old-1".into()], 1, None, false);
    vl.shown.insert("old-0".into());
    vl.set_keys_deduping(vec!["new-0".into(), "new-1".into()], 2, None, false);
    assert!(vl.replaced_view());
    core.commit.virtuals.insert(list_path, vl);
    out.clear();
    core.commit.clean_apply_spans(
        &core.tree,
        &core.scene,
        &core.motion,
        &empty_live,
        &nodes_v,
        &coalesced,
        true,
        |_| 0.0,
        &mut out,
    );
    assert!(
        !memo_reuse::is_in_clean_spans(&out, s1) && !memo_reuse::is_in_clean_spans(&out, s3),
        "replaced_view() must prevent skipping both first and later coalesced sibling roots"
    );
}
