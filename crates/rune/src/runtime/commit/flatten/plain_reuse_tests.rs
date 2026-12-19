//! Parity and coalescing tests for plain same-slot sibling `ReusedSpan` coalescing,
//! preserved `inset_idx`, same-topology `NodeIndex` reuse, and RTL fail-closed placement.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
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
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            // Independent `TextSystem` glyph atlases can pack subpixel glyphs at different shelf
            // origins (`uv[0..2]`) across frames; compare the glyph mask extent (`uv[2..4]`).
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]"
            );
        } else {
            assert_eq!(
                ia.uv.map(f32::to_bits),
                ib.uv.map(f32::to_bits),
                "{label}[{idx}].uv"
            );
        }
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
        let (la, lb) = (a.node_local(idx), b.node_local(idx));
        assert_eq!(la.x.to_bits(), lb.x.to_bits(), "{label}: local.x mismatch at {}", na.path);
        assert_eq!(la.y.to_bits(), lb.y.to_bits(), "{label}: local.y mismatch at {}", na.path);
        assert_eq!(la.w.to_bits(), lb.w.to_bits(), "{label}: local.w mismatch at {}", na.path);
        assert_eq!(la.h.to_bits(), lb.h.to_bits(), "{label}: local.h mismatch at {}", na.path);
        assert_eq!(
            a.node_target(idx).map(f32::to_bits),
            b.node_target(idx).map(f32::to_bits),
            "{label}: target mismatch at {}",
            na.path
        );
        assert_eq!(
            a.node_inset(na).map(f32::to_bits),
            b.node_inset(nb).map(f32::to_bits),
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
                    .virtual_overscan(2.0, 1.75)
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
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);

    let mut fresh = Runtime::new(rt.state.clone(), view, (640.0, 800.0), env);
    fresh.frame(0.0);
    assert_full_parity(&rt, &fresh, "grid-color-mutation");

    // Mutate mid-grid text, size, padding, then resize parent viewport.
    rt.update(|s, tx| {
        tx.instant();
        s.custom_text = Some((61, "UPDATED LONG LABEL 61"));
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    let mut fresh_txt = Runtime::new(rt.state.clone(), view, (640.0, 800.0), env);
    fresh_txt.frame(0.0);
    assert_full_parity(&rt, &fresh_txt, "grid-text-mutation");

    rt.update(|s, tx| {
        tx.instant();
        s.custom_h = Some((62, 48.0));
        s.custom_pad = Some((62, 8.0));
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    let mut fresh_sz = Runtime::new(rt.state.clone(), view, (640.0, 800.0), env);
    fresh_sz.frame(0.0);
    assert_full_parity(&rt, &fresh_sz, "grid-size-pad-mutation");

    rt.set_viewport((420.0, 360.0), 2.0);
    if rt.frame(4.0 / 60.0) || rt.wake_deadline().is_some() {
        for _ in 0..24 {
            if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
                break;
            }
        }
    }
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    let mut fresh_rsz = Runtime::new(rt.state.clone(), view, (420.0, 360.0), env);
    if fresh_rsz.frame(0.0) || fresh_rsz.wake_deadline().is_some() {
        for _ in 0..24 {
            if !fresh_rsz.frame(1.0 / 60.0) && fresh_rsz.wake_deadline().is_none() {
                break;
            }
        }
    }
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
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);

    let mut fresh = Runtime::new(rt.state.clone(), view, (640.0, 200.0), env);
    fresh.frame(0.0);
    assert_full_parity(&rt, &fresh, "rtl-mutation");

    rt.update(|s, tx| {
        tx.instant();
        s.width = 480.0;
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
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
    assert_eq!(
        plain_slot_reuse_hits(),
        32,
        "30 untouched rows + 2 unchanged unkeyed text children inside mutated rows must reuse"
    );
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
    let s3_local = core.node_local(s3);
    let shifted = crate::runtime::MRect::new(
        s3_local.x + 12.0,
        s3_local.y,
        s3_local.w,
        s3_local.h,
    );
    core.scene.set(s3_id, rune_motion::prop::FRAME, shifted);

    let mut out = Vec::new();
    core.commit.clean_apply_spans(
        &core.tree,
        &core.scene,
        &core.motion,
        &empty_live,
        &nodes,
        core.geom(),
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
        .set(s3_id, rune_motion::prop::FRAME, s3_local);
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
        core.geom(),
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

#[test]
fn plain_same_slot_reuse_tracks_whole_rows_inheritance_toggles_and_mixed_siblings() {
    #[derive(Clone)]
    struct WholeRowsState {
        whole: bool,
        revs: Vec<u32>,
    }

    fn list_view(s: &WholeRowsState, _: &mut crate::Cx<WholeRowsState>) -> El {
        let mut list = col().key("list").w_full();
        if s.whole {
            list = list.whole_rows();
        }
        list.children(s.revs.iter().enumerate().map(|(i, &rev)| {
            row()
                .key(format!("r-{i}"))
                .w_full()
                .h(24.0)
                .child(text(format!("Row {i}")).color(Color::WHITE))
                .child(text(format!("v{rev}")).color(Color::WHITE))
        }))
    }

    // 1. Steady-state `.whole_rows()` column: updating 1 of 32 rows hits 31/31 plain reuse slots.
    let mut rt = Runtime::new(
        WholeRowsState {
            whole: true,
            revs: vec![0; 32],
        },
        list_view,
        (400.0, 800.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.revs[5] = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        plain_slot_reuse_hits(),
        32,
        "31/31 untouched rows + 1 unchanged unkeyed label child in r-5 under .whole_rows() must reuse"
    );
    let mut fresh = Runtime::new(
        rt.state.clone(),
        list_view,
        (400.0, 800.0),
        Env::new(true, 2.0),
    );
    fresh.frame(0.0);
    assert_instances_bit_identical(rt.instances(), fresh.instances(), "whole-rows-steady");

    // 2. Ancestor `.whole_rows()` toggle false -> true -> false invalidates on transition, reuses after.
    let mut tog = Runtime::new(
        WholeRowsState {
            whole: false,
            revs: vec![0; 32],
        },
        list_view,
        (400.0, 800.0),
        Env::new(true, 2.0),
    );
    tog.frame(0.0);
    assert!(
        tog.tree
            .nodes
            .iter()
            .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("r-")))
            .all(|n| !n.in_whole_rows())
    );

    reset_plain_slot_reuse_hits();
    tog.update(|s, tx| {
        tx.instant();
        s.whole = true;
    });
    tog.frame(1.0 / 60.0);
    assert_eq!(
        plain_slot_reuse_hits(),
        0,
        "toggling ancestor whole_rows false -> true must miss reuse"
    );
    assert!(
        tog.tree
            .nodes
            .iter()
            .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("r-")))
            .all(|n| n.in_whole_rows())
    );

    reset_plain_slot_reuse_hits();
    tog.update(|s, tx| {
        tx.instant();
        s.revs[3] = 1;
    });
    tog.frame(2.0 / 60.0);
    assert_eq!(
        plain_slot_reuse_hits(),
        32,
        "steady state after whole_rows = true must hit 31 untouched rows + 1 unchanged unkeyed child in r-3"
    );

    reset_plain_slot_reuse_hits();
    tog.update(|s, tx| {
        tx.instant();
        s.whole = false;
    });
    tog.frame(3.0 / 60.0);
    assert_eq!(
        plain_slot_reuse_hits(),
        0,
        "toggling ancestor whole_rows true -> false must miss reuse"
    );
    assert!(
        tog.tree
            .nodes
            .iter()
            .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("r-")))
            .all(|n| !n.in_whole_rows())
    );

    // 3. Mixed child sibling flags: child 0 sets `.whole_rows()`, child 1 does not; child 1 must not inherit child 0's flag.
    #[derive(Clone)]
    struct SibState {
        tick: u32,
        second_whole: bool,
    }
    fn sib_view(s: &SibState, _: &mut crate::Cx<SibState>) -> El {
        let mut c1 = col().key("c1").size(40.0, 20.0);
        if s.second_whole {
            c1 = c1.whole_rows();
        }
        col()
            .key("root")
            .size(200.0, 100.0)
            .child(
                row()
                    .key("pair")
                    .size(120.0, 30.0)
                    .child(col().key("c0").size(40.0, 20.0).whole_rows())
                    .child(c1),
            )
            .child(text(format!("t{}", s.tick)).key("tick").color(Color::WHITE))
    }

    let mut srt = Runtime::new(
        SibState {
            tick: 0,
            second_whole: false,
        },
        sib_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    srt.frame(0.0);
    reset_plain_slot_reuse_hits();
    srt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    srt.frame(1.0 / 60.0);
    assert_eq!(
        plain_slot_reuse_hits(),
        1,
        "untouched pair with mixed whole_rows children must reuse"
    );
    let c0 = srt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("c0"))
        .unwrap();
    let c1 = srt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("c1"))
        .unwrap();
    assert!(
        c0.in_whole_rows() && !c1.in_whole_rows(),
        "child 1 must not inherit child 0's IN_WHOLE_ROWS flag"
    );

    let pair_steady = srt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("pair"))
        .unwrap();
    assert!(
        pair_steady.rebuilt() && !pair_steady.repainted(),
        "steady-state plain-reused pair is marked rebuilt without repaint"
    );

    reset_plain_slot_reuse_hits();
    srt.update(|s, tx| {
        tx.instant();
        s.second_whole = true;
    });
    srt.frame(2.0 / 60.0);
    let pair_after = srt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("pair"))
        .unwrap();
    let c0_after = srt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("c0"))
        .unwrap();
    let c1_after = srt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("c1"))
        .unwrap();
    let tick_after = srt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("tick"))
        .unwrap();
    assert!(
        pair_after.rebuilt(),
        "toggling child 1's whole_rows must invalidate wrapper plain reuse"
    );
    assert!(
        c1_after.rebuilt() && c1_after.in_whole_rows(),
        "child 1 must rebuild with IN_WHOLE_ROWS = true"
    );
    assert!(
        c0_after.rebuilt() && !c0_after.repainted() && c0_after.in_whole_rows(),
        "unchanged keyed c0 plain-reuses independently without repaint"
    );
    assert!(
        tick_after.rebuilt() && !tick_after.repainted(),
        "unchanged keyed tick plain-reuses independently without repaint"
    );
    assert_eq!(
        plain_slot_reuse_hits(),
        2,
        "c0 and tick must independently reuse after pair misses"
    );
}

#[test]
fn plain_reuse_marks_frame_damage_rebuilt_without_repaint_or_memo_reuse_count() {
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        let _ = s.tick;
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(
                row()
                    .key("plain-row")
                    .size(160.0, 28.0)
                    .child(text("Static").key("plain-leaf").color(Color::WHITE)),
            )
            .child(text("Other").key("plain-solo").color(Color::WHITE))
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let row_epoch_before = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("plain-row"))
        .unwrap()
        .epoch();

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(plain_slot_reuse_hits(), 2, "plain-row and plain-solo must both hit plain slot reuse");
    let row_epoch_after = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("plain-row"))
        .unwrap()
        .epoch();
    assert_eq!(row_epoch_after, row_epoch_before, "plain reuse must keep epoch intact for PaintKeep");
    assert_eq!(
        rt.core().commit.memo_reuse.last_reused_nodes,
        0,
        "plain reuse without memo(...) must not count toward MemoReuseCache::last_reused_nodes"
    );
    let dmg = rt.frame_damage();
    assert!(
        dmg.rebuilt.iter().any(|p| p.ends_with("plain-row")),
        "FrameDamage::rebuilt must include plain-reused wrapper (got {:?})",
        dmg.rebuilt
    );
    assert!(
        dmg.rebuilt.iter().any(|p| p.ends_with("plain-leaf")),
        "FrameDamage::rebuilt must include plain-reused child (got {:?})",
        dmg.rebuilt
    );
    assert!(
        dmg.rebuilt.iter().any(|p| p.ends_with("plain-solo")),
        "FrameDamage::rebuilt must include plain-reused leaf (got {:?})",
        dmg.rebuilt
    );
    assert!(
        dmg.repainted.is_empty(),
        "FrameDamage::repainted must stay empty when no node changes paint state (got {:?})",
        dmg.repainted
    );
}
