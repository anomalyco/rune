//! Strict `PaintKeep` parity tests for same-topology fast paths and contiguous sibling
//! `keep_copy_siblings` coalescing under both `strict` verify and `force_copy` modes.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, Direction, El, Env, Runtime, ScrollSpec, TextStyle, col, el, row, text};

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
        if ia.params[1] == crate::render::KIND_GLYPH && ia.radii[3] == 0.0 {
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

fn settle_fresh_frames<S: 'static>(rt: &mut Runtime<S>) {
    if rt.frame(0.0) {
        for _ in 0..12 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    }
}

fn assert_paint_parity<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_instances_bit_identical(rt.instances(), fresh.instances(), label);
    assert_eq!(
        rt.a11y_json(),
        fresh.a11y_json(),
        "{label}: a11y_json mismatch"
    );
    let a = rt.core();
    let b = fresh.core();
    assert_eq!(
        a.paint.drawn.len(),
        b.paint.drawn.len(),
        "{label}: drawn len"
    );
    for (idx, (da, db)) in a.paint.drawn.iter().zip(&b.paint.drawn).enumerate() {
        assert_eq!(
            da.map(f32::to_bits),
            db.map(f32::to_bits),
            "{label}: drawn[{idx}] mismatch"
        );
    }
    assert_eq!(a.hit.hits.len(), b.hit.hits.len(), "{label}: hits len");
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
        assert_eq!(pa, pb, "{label}: hit[{idx}] path");
        assert_eq!(
            ra.map(f32::to_bits),
            rb.map(f32::to_bits),
            "{label}: hit[{idx}] rect"
        );
    }
    assert_eq!(
        a.tree.nodes.len(),
        b.tree.nodes.len(),
        "{label}: node count"
    );
    for (idx, (na, nb)) in a.tree.nodes.iter().zip(&b.tree.nodes).enumerate() {
        let pa = a.scene.presented(na.id).expect("rt presented");
        let pb = b.scene.presented(nb.id).expect("fresh presented");
        assert_eq!(
            [pa.rect.x, pa.rect.y, pa.rect.w, pa.rect.h].map(f32::to_bits),
            [pb.rect.x, pb.rect.y, pb.rect.w, pb.rect.h].map(f32::to_bits),
            "{label}: scene rect[{idx}] mismatch"
        );
    }
}

#[test]
fn bulk_sibling_keep_copy_on_virtual_grid_matches_fresh_strict_and_force_copy() {
    #[derive(Clone)]
    struct GridState {
        active: usize,
        custom_text: Option<(usize, &'static str)>,
        custom_h: Option<(usize, f32)>,
        rtl: bool,
    }

    fn view(s: &GridState, _: &mut Cx<GridState>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        let mut grid = col()
            .key("vgrid")
            .w_full()
            .gap(4.0)
            .virtual_grid_cols(6)
            .virtual_grid(
                120,
                (96.0, 32.0),
                |_: &GridState, i| format!("g-{i}").into(),
                move |s: &GridState, i| {
                    let fill = if i == s.active {
                        Color {
                            r: 0.9,
                            g: 0.3,
                            b: 0.2,
                            a: 1.0,
                        }
                    } else {
                        Color {
                            r: 0.14,
                            g: 0.16,
                            b: 0.22,
                            a: 1.0,
                        }
                    };
                    let h = s
                        .custom_h
                        .filter(|&(idx, _)| idx == i)
                        .map_or(32.0, |(_, h)| h);
                    let label = s
                        .custom_text
                        .filter(|&(idx, _)| idx == i)
                        .map(|(_, t)| t.to_owned())
                        .unwrap_or_else(|| format!("G{i}"));
                    row()
                        .size(96.0, h)
                        .padding(4.0)
                        .fill(fill)
                        .child(text(label).font(font).color(Color::WHITE).truncate())
                },
            );
        if s.rtl {
            grid = grid.dir(Direction::Rtl);
        }
        col()
            .key("vp")
            .w_full()
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(grid)
    }

    let env = Env::new(true, 2.0);
    let init = GridState {
        active: 0,
        custom_text: None,
        custom_h: None,
        rtl: false,
    };
    let mut rt_verify = Runtime::new(init.clone(), view, (640.0, 800.0), env);
    rt_verify.set_paint_keep_strict(true);
    let mut rt_copy = Runtime::new(init, view, (640.0, 800.0), env);
    rt_copy.set_paint_keep_strict(true);
    rt_copy.set_paint_keep_copies(true);

    rt_verify.frame(0.0);
    rt_copy.frame(0.0);

    // Frame 1: warm `k.end` and `same_topo`.
    for rt in [&mut rt_verify, &mut rt_copy] {
        rt.update(|s, tx| {
            tx.instant();
            s.active = 60;
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt_verify.core().paint.keep.or_init().check_mismatches, 0);

    // Frames 2, 3, 4: steady-state mutations must keep `same_topo_known`, `fast_clean_own`,
    // and bulk sibling copies active across consecutive painted commits (not just Frame 2!).
    for (step, next_active) in [(2u32, 61usize), (3, 62), (4, 63)] {
        reset_sibling_bulk_copy_stats();
        rt_copy.update(|s, tx| {
            tx.instant();
            s.active = next_active;
        });
        rt_copy.frame(f64::from(step) / 60.0);
        let (bulk_copies, absorbed) = sibling_bulk_copy_stats();
        assert_eq!(
            bulk_copies, 2,
            "frame {step}: expected 2 bulk sibling copies around mutated cells, got {bulk_copies}"
        );
        assert!(
            absorbed >= 100,
            "frame {step}: expected >= 100 clean grid cells absorbed, got {absorbed}"
        );
        assert!(
            rt_copy.core().paint.keep.or_init().last_same_topo_fast,
            "frame {step}: same_topo_known fast path must stay active after prior paint"
        );
        assert!(
            rt_copy.core().paint.keep.or_init().last_clean_span_fast,
            "frame {step}: fast_clean_own span path must stay active after prior paint"
        );

        rt_verify.update(|s, tx| {
            tx.instant();
            s.active = next_active;
        });
        rt_verify.frame(f64::from(step) / 60.0);
        assert_eq!(rt_verify.core().paint.keep.or_init().check_mismatches, 0);
        assert!(
            rt_verify.core().paint.keep.or_init().last_same_topo_fast,
            "frame {step}: verify runtime must keep same_topo_known active"
        );
    }

    let mut fresh = Runtime::new(rt_copy.state.clone(), view, (640.0, 800.0), env);
    fresh.frame(0.0);
    assert_paint_parity(&rt_copy, &fresh, "grid-bulk-copy-color");
    assert_paint_parity(&rt_verify, &fresh, "grid-verify-color");

    // Frame 3: mid-grid text mutation.
    for rt in [&mut rt_verify, &mut rt_copy] {
        rt.update(|s, tx| {
            tx.instant();
            s.custom_text = Some((61, "CHANGED TEXT 61"));
        });
        rt.frame(3.0 / 60.0);
    }
    assert_eq!(rt_verify.core().paint.keep.or_init().check_mismatches, 0);
    let mut fresh_txt = Runtime::new(rt_copy.state.clone(), view, (640.0, 800.0), env);
    fresh_txt.frame(0.0);
    assert_paint_parity(&rt_copy, &fresh_txt, "grid-bulk-copy-text");

    // Frame 4: mid-grid size mutation.
    for rt in [&mut rt_verify, &mut rt_copy] {
        rt.update(|s, tx| {
            tx.instant();
            s.custom_h = Some((62, 52.0));
        });
        rt.frame(4.0 / 60.0);
    }
    assert_eq!(rt_verify.core().paint.keep.or_init().check_mismatches, 0);
    let mut fresh_sz = Runtime::new(rt_copy.state.clone(), view, (640.0, 800.0), env);
    fresh_sz.frame(0.0);
    assert_paint_parity(&rt_copy, &fresh_sz, "grid-bulk-copy-size");

    // Frame 5: viewport resize.
    for rt in [&mut rt_verify, &mut rt_copy] {
        rt.set_viewport((420.0, 360.0), 2.0);
        rt.frame(5.0 / 60.0);
    }
    assert_eq!(rt_verify.core().paint.keep.or_init().check_mismatches, 0);
    let mut fresh_rsz = Runtime::new(rt_copy.state.clone(), view, (420.0, 360.0), env);
    settle_fresh_frames(&mut fresh_rsz);
    assert_paint_parity(&rt_copy, &fresh_rsz, "grid-bulk-copy-resize");

    // Frame 6: post-resize cell mutation resumes bulk sibling copy cleanly.
    reset_sibling_bulk_copy_stats();
    rt_copy.update(|s, tx| {
        tx.instant();
        s.active = 12;
    });
    rt_copy.frame(6.0 / 60.0);
    let (bulk_after, absorbed_after) = sibling_bulk_copy_stats();
    assert!(
        bulk_after >= 1 && absorbed_after >= 40,
        "post-resize bulk copy must resume"
    );
    let mut fresh_post = Runtime::new(rt_copy.state.clone(), view, (420.0, 360.0), env);
    settle_fresh_frames(&mut fresh_post);
    assert_paint_parity(&rt_copy, &fresh_post, "grid-bulk-copy-post-resize");

    // Frame 7: switching grid container to RTL must stay bit-identical vs fresh under strict + force_copy.
    for rt in [&mut rt_verify, &mut rt_copy] {
        rt.update(|s, tx| {
            tx.instant();
            s.rtl = true;
        });
        rt.frame(7.0 / 60.0);
    }
    assert_eq!(rt_verify.core().paint.keep.or_init().check_mismatches, 0);
    let mut fresh_rtl = Runtime::new(rt_copy.state.clone(), view, (420.0, 360.0), env);
    settle_fresh_frames(&mut fresh_rtl);
    assert_paint_parity(&rt_copy, &fresh_rtl, "grid-bulk-copy-rtl");
}

#[test]
fn bulk_sibling_keep_copy_rebases_mixed_hits_accurately() {
    #[derive(Clone)]
    struct State {
        active: usize,
        clicks: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        col()
            .key("rows")
            .w_full()
            .gap(2.0)
            .children((0..20).map(|i| {
                let fill = if i == s.active {
                    Color {
                        r: 0.85,
                        g: 0.35,
                        b: 0.2,
                        a: 1.0,
                    }
                } else {
                    Color {
                        r: 0.16,
                        g: 0.18,
                        b: 0.22,
                        a: 1.0,
                    }
                };
                let mut item = row()
                    .key(format!("item-{i}"))
                    .w_full()
                    .h(22.0)
                    .px(6.0)
                    .fill(fill)
                    .child(text(format!("Item {i}")).font(font).color(Color::WHITE));
                // Deliberately leave sibling 0 without a hit handler and attach handlers to odd
                // siblings so `merged_ranges[0]` starts at a non-zero sibling inside the bulk run.
                if i % 2 == 1 {
                    item = item.on_press(|st: &mut State| st.clicks += 1);
                }
                item
            }))
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(
        State {
            active: 0,
            clicks: 0,
        },
        view,
        (320.0, 520.0),
        env,
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);

    // Warm frame 1, then test frame 2 bulk sibling copy across mixed hit/non-hit siblings.
    rt.update(|s, tx| {
        tx.instant();
        s.active = 10;
    });
    rt.frame(1.0 / 60.0);

    reset_sibling_bulk_copy_stats();
    rt.update(|s, tx| {
        tx.instant();
        s.active = 11;
    });
    rt.frame(2.0 / 60.0);
    let (bulk_copies, absorbed) = sibling_bulk_copy_stats();
    assert_eq!(
        bulk_copies, 2,
        "expected 2 bulk sibling runs around mutated items [10, 11]"
    );
    assert_eq!(
        absorbed, 18,
        "all 18 untouched siblings must absorb into the 2 bulk copies"
    );

    let mut fresh = Runtime::new(rt.state.clone(), view, (320.0, 520.0), env);
    fresh.frame(0.0);
    assert_paint_parity(&rt, &fresh, "mixed-hits-bulk-copy");

    // Verify rebased hit targets still deliver real clicks on a bulk-copied odd sibling.
    rt.click("item-3");
    rt.frame(3.0 / 60.0);
    assert_eq!(
        rt.state.clicks, 1,
        "click on bulk-copied sibling must fire handler"
    );
}

#[test]
fn keep_swap_no_zerofill_matches_fresh_across_bulk_hidden_shrink_grow_and_lifted_layers() {
    #[derive(Clone)]
    struct State {
        count: usize,
        active: usize,
        hide_odd: bool,
        show_lifted: bool,
        fold_opacity: f32,
    }
    const BG: Color = Color {
        r: 0.08,
        g: 0.09,
        b: 0.12,
        a: 1.0,
    };
    const HI: Color = Color {
        r: 0.25,
        g: 0.45,
        b: 0.78,
        a: 1.0,
    };
    const BADGE: Color = Color {
        r: 0.75,
        g: 0.25,
        b: 0.2,
        a: 1.0,
    };

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        let mut root = col()
            .key("root")
            .w_full()
            .h_full()
            .gap(2.0)
            .child(
                col()
                    .key("fold-wrap")
                    .w_full()
                    .h(26.0)
                    .layer_opacity(s.fold_opacity)
                    .child(el().key("fold-box").size(80.0, 20.0).fill(BADGE)),
            )
            .children((0..s.count).map(|i| {
                let mut r = row()
                    .key(format!("r-{i}"))
                    .w_full()
                    .h(20.0)
                    .fill(if i == s.active { HI } else { BG })
                    .child(text(format!("Row {i}")).font(font).color(Color::WHITE));
                if s.hide_odd && i % 2 == 1 {
                    r = r.hidden(true);
                }
                r
            }));
        if s.show_lifted {
            root = root.child(
                el().key("lifted-badge")
                    .raise()
                    .size(40.0, 20.0)
                    .fill(BADGE),
            );
        }
        root
    }

    let env = Env::new(true, 1.0);
    let steps: &[(&str, fn(&mut State))] = &[
        ("bulk-copy-steady-len", |s| s.active = 12),
        ("hidden-nodes-with-fold", |s| {
            s.hide_odd = true;
            s.active = 14;
        }),
        ("shrink-tree", |s| {
            s.count = 10;
            s.hide_odd = false;
            s.active = 4;
        }),
        ("grow-tree", |s| {
            s.count = 40;
            s.active = 18;
        }),
        ("lifted-overlay-on", |s| {
            s.show_lifted = true;
            s.active = 19;
        }),
        ("lifted-overlay-off", |s| {
            s.show_lifted = false;
            s.active = 20;
            s.fold_opacity = 0.6;
        }),
    ];

    for (mode, force_copy) in [("strict-verify", false), ("force-copy", true)] {
        let mut rt = Runtime::new(
            State {
                count: 32,
                active: 0,
                hide_odd: false,
                show_lifted: false,
                fold_opacity: 0.85,
            },
            view,
            (320.0, 240.0),
            env,
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(force_copy);
        rt.frame(0.0);

        for (idx, &(label, mutate)) in steps.iter().enumerate() {
            rt.update(|s, tx| {
                tx.instant();
                mutate(s);
            });
            rt.frame((idx + 1) as f64 / 60.0);
            assert_eq!(
                rt.paint_keep_mismatches(),
                0,
                "{mode}/{label}: strict mismatches"
            );
            let k = rt.core().paint.keep.or_init();
            assert_eq!(
                k.recs.len(),
                rt.tree.nodes.len(),
                "{mode}/{label}: recs len"
            );
            assert_eq!(
                k.shift.len(),
                rt.tree.nodes.len(),
                "{mode}/{label}: shift len"
            );
            assert!(
                k.recs.iter().all(|r| r.id != NodeId(u64::MAX - 1)),
                "{mode}/{label}: poisoned PaintRec remained after paint"
            );
            assert!(
                k.shift.iter().all(|sr| sr.inh_base != u64::MAX),
                "{mode}/{label}: poisoned ShiftRec remained after paint"
            );
            let mut fresh = Runtime::new(rt.state.clone(), view, (320.0, 240.0), env);
            fresh.frame(0.0);
            assert_paint_parity(&rt, &fresh, &format!("{mode}/{label}"));
        }
    }
}
#[test]
fn on_identity_nodes_gen_chains_paint_keep_and_prev_summary_across_measure_bumps() {
    #[derive(Clone, Default)]
    struct S {
        tick: u32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        col()
            .key("root")
            .size(280.0, 160.0)
            .child(el().key("hdr").size(260.0, 24.0).child(text(format!("t={}", s.tick)).font(style)))
            .child(crate::memo("stable", 0u32, move || {
                col()
                    .key("stable-box")
                    .size(260.0, 80.0)
                    .child(el().key("row-0").size(240.0, 24.0).child(text("Row 0").font(style)))
                    .child(el().key("row-1").size(240.0, 24.0).child(text("Row 1").font(style)))
            }))
    }

    let mut rt = Runtime::new(S::default(), view, (280.0, 160.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    // Frame 1: warm `fits_stamp`, `end_nodes_gen`, and `same_topo`.
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    rt.frame(1.0 / 60.0);
    let g0 = rt.core().tree.nodes_gen();
    assert!(rt.core().paint.keep.or_init().matches_cur_nodes_gen(g0));
    assert_eq!(rt.core().paint.keep.or_init().end_nodes_gen, Some(g0));
    assert!(rt.core().paint.keep.or_init().fits_stamp.is_some_and(|(g, ..)| g == g0));

    // Identity generation bump (measurement / retry restore) must keep PaintKeep & prev_summary chained.
    rt.core_mut().advance_measure_nodes_gen();
    let g1 = rt.core().tree.nodes_gen();
    assert!(g1 > g0);
    assert!(rt.core().paint.keep.or_init().matches_cur_nodes_gen(g1));
    assert_eq!(rt.core().paint.keep.or_init().end_nodes_gen, Some(g1));
    assert!(rt.core().paint.keep.or_init().fits_stamp.is_some_and(|(g, ..)| g == g1));
    assert!(rt.core().commit.prev_summary_matches(
        g1,
        rt.core().commit.memo.present_len,
        rt.core().tree.nodes.len(),
        rt.core().tree.nodes.as_ptr() as usize,
    ));

    // Next same-topology commit still hits `same_topo_known` fast path with zero mismatches.
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 2;
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(
        rt.core().paint.keep.or_init().last_same_topo_fast,
        "same_topo_known fast path must stay active after identity nodes_gen bump"
    );
}

#[test]
fn passive_matched_hits_paint_keep_layout_shift_and_subsequent_flight_takeoff() {
    #[derive(Clone)]
    struct S {
        tick: u32,
        spacer_w: f32,
        active_b: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = TextStyle::new(13.0, 400.0);
        let pill = |k: &str| {
            el().key(k)
                .matched("nav-pill")
                .size(48.0, 18.0)
                .radius(4.0)
                .fill(Color::srgb(0x408CF2))
        };
        let mut tab_a = row()
            .key("tab-a")
            .size(110.0, 28.0)
            .fill(Color::srgb(0x24262E))
            .child(text("Overview").font(style));
        if !s.active_b {
            tab_a = tab_a.child(pill("pill-a"));
        }
        let mut nav = col().key("nav").size(120.0, 80.0).gap(4.0).child(tab_a);
        if s.active_b {
            nav = nav.child(
                row()
                    .key("tab-b")
                    .size(110.0, 28.0)
                    .fill(Color::srgb(0x24262E))
                    .child(text("Settings").font(style))
                    .child(pill("pill-b")),
            );
        }
        let spacer_fill = if s.tick % 2 == 0 { Color::srgb(0x181A20) } else { Color::srgb(0x1C1F26) };
        col()
            .key("root")
            .size(360.0, 140.0)
            .child(el().key("hdr").size(340.0, 24.0).child(text(format!("t={}", s.tick)).font(style)))
            .child(
                row()
                    .key("bar")
                    .size(360.0, 80.0)
                    .child(el().key("spacer").size(s.spacer_w, 80.0).fill(spacer_fill))
                    .child(nav),
            )
    }

    let env = Env::new(true, 1.0);
    for (mode, force_copy) in [("strict-verify", false), ("force-copy", true)] {
        let init = S { tick: 0, spacer_w: 20.0, active_b: false };
        let mut rt = Runtime::new(init.clone(), view, (360.0, 140.0), env);
        let mut fresh = Runtime::new(init, view, (360.0, 140.0), env);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(force_copy);
        rt.frame(0.0);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(0.0);

        let pill_idx = rt
            .core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some("pill-a"))
            .expect("pill-a node");
        let nav_idx = rt
            .core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some("nav"))
            .expect("nav node");
        let nav_len = rt.core().paint.keep.or_init().recs[nav_idx].end as usize - nav_idx;
        assert!(nav_len >= 4, "{mode}: nav subtree must contain nav + tab-a + text + pill-a");

        // 1. Both hdr and spacer mutate; ONLY the passive El::matched `nav` subtree is clean.
        for r in [&mut rt, &mut fresh] {
            r.update(|s, tx| {
                tx.instant();
                s.tick = 1;
            });
        }
        rt.frame(1.0 / 60.0);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0, "{mode}: tick mismatches");
        assert_eq!(rt.core().paint.keep.or_init().why[0], 0, "{mode}: passive El::matched must record zero unfit nodes");
        assert!(
            (rt.core().paint.keep.or_init().scan_flags[pill_idx] & SCAN_FITS) != 0
                && (rt.core().paint.keep.or_init().scan_flags[pill_idx] & SCAN_KEEP) != 0,
            "{mode}: passive El::matched pill-a must pass SCAN_FITS and SCAN_KEEP"
        );
        assert!(
            rt.core().paint.keep.or_init().recs[nav_idx].keep() && rt.core().paint.keep.or_init().recs[pill_idx].keep(),
            "{mode}: nav subtree and passive El::matched pill-a must remain keep-eligible"
        );
        assert_eq!(
            rt.core().paint.keep.or_init().unshifted_kept,
            nav_len,
            "{mode}: exact passive El::matched nav subtree ({nav_len} nodes) must be reused via PaintKeep"
        );
        assert_paint_parity(&rt, &fresh, &format!("{mode}: passive matched PaintKeep"));

        // 2. Both hdr and spacer mutate and spacer widens; ONLY the passive El::matched `nav`
        //    subtree is eligible for horizontal LayoutShift.
        let shifted_before = rt.core().paint.keep.or_init().stats.shifted_hits;
        for r in [&mut rt, &mut fresh] {
            r.update(|s, tx| {
                tx.instant();
                s.tick = 2;
                s.spacer_w = 84.0;
            });
        }
        rt.frame(1.0 / 60.0);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0, "{mode}: layout shift mismatches");
        assert_eq!(rt.core().paint.keep.or_init().why[0], 0, "{mode}: layout shift must record zero unfit nodes");
        assert_eq!(rt.core().paint.keep.or_init().unshifted_kept, 0, "{mode}: no unrelated unshifted nodes on shift step");
        assert!(
            rt.core().paint.keep.or_init().recs[pill_idx].keep(),
            "{mode}: passive El::matched pill-a must stay keep-eligible across LayoutShift"
        );
        assert_eq!(
            rt.core().paint.keep.or_init().stats.shifted_hits - shifted_before,
            nav_len as u64,
            "{mode}: exact passive El::matched nav subtree ({nav_len} nodes) must reuse via LayoutShift"
        );
        assert_paint_parity(&rt, &fresh, &format!("{mode}: passive matched LayoutShift"));

        // 3. Subsequent matched flight takeoff from the kept/shifted source matches fresh paint.
        for r in [&mut rt, &mut fresh] {
            r.update(|s, _| {
                s.active_b = true;
            });
        }
        for step in 0..8 {
            rt.frame(1.0 / 60.0);
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);
            if step == 0 {
                assert!(
                    !rt.core().motion.flying.is_empty(),
                    "{mode}: matched flight must take off from kept/shifted source"
                );
            }
            assert_eq!(rt.paint_keep_mismatches(), 0, "{mode}: flight step={step} mismatches");
            assert_paint_parity(&rt, &fresh, &format!("{mode}: passive matched flight step={step}"));
        }
    }
}
