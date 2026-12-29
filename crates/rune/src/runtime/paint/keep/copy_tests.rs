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

fn settle_fresh_frames<S: 'static>(rt: &mut Runtime<S>) {
    let mut more = rt.frame(0.0);
    for _ in 0..40 {
        if !more && rt.wake_deadline().is_none() {
            break;
        }
        more = rt.frame(1.0 / 60.0);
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
    assert_eq!(a.tree.live_len(), b.tree.live_len(), "{label}: live node count");
    for (idx, ((sa, _), (sb, _))) in a.tree.walk_nodes().zip(b.tree.walk_nodes()).enumerate() {
        let da = a.paint.drawn.get(sa).copied().unwrap_or([0.0; 4]);
        let db = b.paint.drawn.get(sb).copied().unwrap_or([0.0; 4]);
        assert_eq!(
            da.map(f32::to_bits),
            db.map(f32::to_bits),
            "{label}: drawn[{idx}] mismatch (slots {sa} vs {sb})"
        );
    }
    assert_eq!(a.hit.hits.len(), b.hit.hits.len(), "{label}: hits len");
    for (idx, ((ida, ra), (idb, rb))) in a.hit.hits.iter().zip(&b.hit.hits).enumerate() {
        let pa = a
            .tree
            .node_index
            .get(ida)
            .map(|i| a.tree.node(i).path.as_str());
        let pb = b
            .tree
            .node_index
            .get(idb)
            .map(|i| b.tree.node(i).path.as_str());
        assert_eq!(pa, pb, "{label}: hit[{idx}] path");
        assert_eq!(
            ra.map(f32::to_bits),
            rb.map(f32::to_bits),
            "{label}: hit[{idx}] rect"
        );
    }
    assert_eq!(
        a.tree.live_len(),
        b.tree.live_len(),
        "{label}: node count"
    );
    for (idx, ((_, na), (_, nb))) in a.tree.walk_nodes().zip(b.tree.walk_nodes()).enumerate() {
        let pa = a.scene_presented(na.id).expect("rt presented");
        let pb = b.scene_presented(nb.id).expect("fresh presented");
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
            .virtual_grid_cols(6).virtual_overscan(2.0, 1.75)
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

    // Frame 5: viewport resize (settle deferred overscan before comparing).
    for rt in [&mut rt_verify, &mut rt_copy] {
        rt.set_viewport((420.0, 360.0), 2.0);
        let mut m = rt.frame(5.0 / 60.0); for _ in 0..40 { if !m && rt.wake_deadline().is_none() { break; } m = rt.frame(1.0 / 60.0); }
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
                rt.tree.slot_cap(),
                "{mode}/{label}: recs len"
            );
            assert_eq!(
                k.shift.len(),
                rt.tree.slot_cap(),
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
        rt.core().tree.present_count(),
        rt.core().tree.live_len(),
        rt.core().tree.slot_cap(),
        rt.core().tree.storage_ptr(),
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
            .find_slot(|n| n.key.as_deref() == Some("pill-a"))
            .expect("pill-a node");
        let nav_idx = rt
            .core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some("nav"))
            .expect("nav node");
        let nav_len = rt.core().paint.keep.or_init().recs[nav_idx].subtree_len as usize;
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

#[test]
fn scan_clean_gates_on_prev_keep_without_poisoning_folded_layer_owner() {
    use crate::frame::stage::{FrameGate, new_host_observability};
    use crate::{App, AppSpec};

    #[derive(Default)]
    struct State {
        tick: u32,
        flip_wrap: bool,
        extra: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let fold_box = crate::memo("fold-box", (), || {
            el().key("fold-box").size(40.0, 20.0).fill(Color::WHITE)
        });
        let fold_wrap = col()
            .key("fold-wrap")
            .size(40.0, 20.0)
            .layer_opacity(if s.flip_wrap { 0.4 } else { 0.5 })
            .child(fold_box);
        let fill = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
        let mut root = col()
            .key("root")
            .size(200.0, 160.0)
            .child(fold_wrap)
            .child(el().key("ticker").size(20.0, 20.0).fill(fill));
        if s.extra {
            root = root.child(el().key("extra").size(20.0, 20.0).fill(Color::WHITE));
        }
        root
    }

    let gate = FrameGate::new(false);
    let mut app = App::new(AppSpec::new("pk-fold", (200.0, 160.0), || (), |_, _| el()))
        .on_frame_observation_when(gate.clone(), |_| {});
    let obs = new_host_observability(app.observability.take(), Some("pk-fold"));

    let mut rt = Runtime::new(State::default(), view, (200.0, 160.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);

    let key_idx = |rt: &Runtime<State>, key: &str| {
        rt.core().tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap()
    };
    let wrap_i = key_idx(&rt, "fold-wrap");
    let box_i = key_idx(&rt, "fold-box");
    let box_epoch0 = rt.core().tree.node(box_i).epoch;
    assert!(rt.core().paint.keep.or_init().recs[wrap_i].keep(), "folding owner stays keepable");
    assert!(!rt.core().paint.keep.or_init().recs[box_i].keep(), "folded child loses keep");

    let dt = 1.0 / 60.0;
    for (step, extra, expect_same_topo) in [(1u32, false, true), (2, false, true), (3, true, false)] {
        rt.update(|s, tx| {
            tx.instant();
            s.tick = step;
            s.extra = extra;
        });
        rt.frame(dt);
        let k = rt.core().paint.keep.or_init();
        let wi = key_idx(&rt, "fold-wrap");
        let bi = key_idx(&rt, "fold-box");
        assert!(k.on, "step {step}: PaintKeep must be active");
        assert_eq!(k.last_same_topo, expect_same_topo, "step {step}: same_topo mismatch");
        assert!(k.scan_flag(wi, SCAN_CLEAN) && k.scan_flag(wi, SCAN_LAYOUT_CAND), "step {step}: owner stays clean");
        assert!(!k.scan_flag(bi, SCAN_CLEAN) && !k.scan_flag(bi, SCAN_LAYOUT_CAND), "step {step}: !keep child stripped");
        assert!(k.recs[wi].keep() && !k.recs[bi].keep(), "step {step}: keep bits preserved");
    }

    let mut prev_reasons = rt.core().fast_path_paint_keep_snapshot().miss_reasons;
    let mut step_delta = |rt: &mut Runtime<State>, seq: u64, f: fn(&mut Runtime<State>)| {
        f(rt);
        {
            let _scope = obs.scope_stages(Some(seq));
            rt.frame(dt);
        }
        let cur = rt.core().fast_path_paint_keep_snapshot().miss_reasons;
        let mut d = [0u64; PaintKeepMissReason::COUNT];
        for i in 0..PaintKeepMissReason::COUNT {
            d[i] = cur[i] - prev_reasons[i];
        }
        prev_reasons = cur;
        d
    };
    gate.set_enabled(true);

    let d_fold = step_delta(&mut rt, 4, |rt| {
        rt.update(|s, tx| { tx.instant(); s.tick = 4; s.flip_wrap = true; });
    });
    let wi = key_idx(&rt, "fold-wrap");
    let bi = key_idx(&rt, "fold-box");
    assert_eq!(rt.core().tree.node(bi).epoch, box_epoch0, "memo child keeps epoch");
    assert!(!rt.core().paint.keep.or_init().scan_flag(wi, SCAN_CLEAN));
    assert!(!rt.core().paint.keep.or_init().scan_flag(bi, SCAN_CLEAN));
    assert!(d_fold[PaintKeepMissReason::KeepDisabled as usize] >= 1, "d_fold={d_fold:?}");
    assert_eq!(d_fold[PaintKeepMissReason::Other as usize], 0, "d_fold={d_fold:?}");
    assert_eq!(rt.paint_keep_mismatches(), 0);

    let d_off = step_delta(&mut rt, 5, |rt| {
        rt.update(|s, tx| { tx.instant(); s.tick = 5; });
        rt.core_mut().paint.keep.or_insert().off_once = true;
    });
    assert!(d_off[PaintKeepMissReason::KeepDisabled as usize] >= 1, "d_off={d_off:?}");
    assert_eq!(d_off[PaintKeepMissReason::Other as usize], 0, "d_off={d_off:?}");

    let d_nokey = step_delta(&mut rt, 6, |rt| {
        rt.update(|s, tx| { tx.instant(); s.tick = 6; });
        rt.core_mut().paint.keep.or_insert().key = None;
    });
    assert!(d_nokey[PaintKeepMissReason::NoPrevKey as usize] >= 1, "d_nokey={d_nokey:?}");
    assert_eq!(d_nokey[PaintKeepMissReason::Other as usize], 0, "d_nokey={d_nokey:?}");
}

#[test]
fn record_begin_off_classifies_off_once_and_no_prev_key() {
    use PaintKeepMissReason as R;
    let mut k = PaintKeep::default();
    let cases = [
        (false, 4, None, Some(1), true, R::FirstPaint),
        (true, 3, None, Some(1), true, R::KeepDisabled),
        (true, 2, None, Some(1), false, R::NoPrevKey),
        (true, 5, Some(1), Some(2), false, R::StyleChanged),
        (true, 1, Some(1), Some(1), false, R::Other),
    ];
    for (has_prev, n, prev_key, key, was_off_once, expected) in cases {
        k.prev.clear();
        if has_prev { k.prev.push(PaintRec::default()); }
        let before = k.stats.miss_reasons;
        k.begin_frame_telemetry(true);
        k.record_begin_off(n, false, prev_key, key, true, was_off_once, false);
        k.commit_pass_telemetry();
        let mut expected_arr = before;
        expected_arr[expected as usize] += n as u64;
        assert_eq!(k.stats.miss_reasons, expected_arr, "expected {expected:?}");
    }
}

#[test]
fn zero_delta_keep_copy_matches_fresh_and_shifted_parity() {
    #[derive(Clone, Default)]
    struct State { tick: u32, prefix: bool, prefix_hit: bool }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        let tf = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
        let mut tick_el = el().key("tick").size(20.0, 10.0).fill(tf);
        if s.prefix_hit { tick_el = tick_el.hit(); }
        let mut root = col().key("root").size(240.0, 200.0).child(tick_el);
        if s.prefix { root = root.child(el().key("pre").size(0.0, 0.0).fill(Color::WHITE)); }
        root.child(crate::memo("plain", (), || col().key("plain").size(40.0, 20.0)
                .child(el().key("p0").size(10.0, 10.0).fill(Color::WHITE))
                .child(el().key("p1").size(10.0, 10.0).fill(Color::BLACK))))
            .child(el().key("s0").size(10.0, 10.0).fill(tf))
            .child(crate::memo("glyph", (), move || text("Glyph").key("glyph").font(font).color(Color::WHITE)))
            .child(el().key("s1").size(10.0, 10.0).fill(tf))
            .child(crate::memo("rich", (), move || col().key("rich").size(80.0, 20.0).hit().child(text("Alpha").font(font).color(Color::WHITE))))
            .child(el().key("s2").size(10.0, 10.0).fill(tf))
            .child(crate::memo("ra", (), move || col().key("ra").size(80.0, 20.0).hit().child(text("Beta").font(font).color(Color::WHITE))))
            .child(crate::memo("rb", (), move || col().key("rb").size(80.0, 20.0).hit().child(text("Gamma").font(font).color(Color::WHITE))))
    }
    let env = Env::new(true, 1.0);
    for force_copy in [false, true] {
        let mut rt = Runtime::new(State::default(), view, (240.0, 200.0), env);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(force_copy);
        rt.frame(0.0);
        for (step, prefix, prefix_hit, expect) in [(1u32, false, false, 0u8), (2, false, false, 1), (3, false, true, 0), (4, true, true, 2), (5, true, true, 0), (6, true, true, 1)] {
            reset_zero_delta_copy_stats();
            rt.update(|s, tx| { tx.instant(); (s.tick, s.prefix, s.prefix_hit) = (step, prefix, prefix_hit); });
            rt.frame(f64::from(step) / 60.0);
            assert_eq!(rt.paint_keep_mismatches(), 0, "copy={force_copy} step={step}");
            if force_copy && expect == 1 {
                let (no_ex, with_ex) = zero_delta_copy_stats();
                assert!(no_ex >= 1 && with_ex >= 3, "step={step}: no_ex={no_ex} with_ex={with_ex}");
            } else if force_copy && expect == 2 {
                // Under stable SlotIds, inserting a sibling prefix keeps `o == i` on surviving nodes.
                let (no_ex, with_ex) = zero_delta_copy_stats();
                assert!(with_ex >= 1 || no_ex >= 1, "step={step}: stable SlotId preserves zero-delta copy");
            }
            let mut fresh = Runtime::new(rt.state.clone(), view, (240.0, 200.0), env);
            fresh.frame(0.0);
            assert_paint_parity(&rt, &fresh, &format!("copy={force_copy} step={step}"));
        }
    }
}

#[test]
fn subtree_unfit_skips_poisoned_ancestor_inh_keys_and_preserves_keepable() {
    #[derive(Clone)]
    struct State { tick: u32, dirty_leaf: bool, blur: crate::Live<f32> }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tf = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
        let df = if s.dirty_leaf { Color::WHITE } else { Color::BLACK };
        col().key("root").size(200.0, 160.0)
            .child(el().key("tick").size(10.0, 10.0).fill(tf))
            .child(col().key("outer").size(80.0, 40.0).opacity(0.9)
                .child(col().key("poisoned").size(60.0, 30.0)
                    .child(el().key("live").size(20.0, 20.0).fill(Color::WHITE).live_blur(&s.blur))))
            .child(crate::memo("keepable", s.dirty_leaf, move || col().key("keepable").size(60.0, 30.0).child(el().key("leaf").size(20.0, 20.0).fill(df))))
    }
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { tick: 0, dirty_leaf: false, blur: crate::Live::new(0.0) }, view, (200.0, 160.0), env);
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let idx = |rt: &Runtime<State>, k: &str| rt.core().tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap();
    rt.update(|s, tx| { tx.instant(); s.tick = 1; s.dirty_leaf = true; });
    rt.frame(1.0 / 60.0);
    let mut fresh = Runtime::new(rt.state.clone(), view, (200.0, 160.0), env);
    fresh.frame(0.0);
    let (pi, li, ki) = (idx(&rt, "poisoned"), idx(&rt, "live"), idx(&rt, "keepable"));
    {
        let k = rt.core().paint.keep.or_init();
        let fk = fresh.core().paint.keep.or_init();
        assert_eq!(k.subtree_unfit.get(pi).copied(), Some(true));
        assert_ne!(k.subtree_unfit.get(ki).copied(), Some(true));
        assert_eq!((k.recs[pi].inh, k.shift[pi].inh_base, k.shift[pi].origin_id), (0, 0, 0));
        assert!(!k.recs[pi].keep() && k.recs[ki].keep() && !k.scan_flag(ki, SCAN_CLEAN) && k.recs[ki].inh != 0);
        assert_eq!((k.recs[pi].inh, k.recs[ki].inh), (fk.recs[pi].inh, fk.recs[ki].inh));
    }
    for n in [pi, li, ki] {
        assert_eq!(rt.core().paint.inh_scratch[n].opacity.to_bits(), fresh.core().paint.inh_scratch[n].opacity.to_bits());
    }
    assert_paint_parity(&rt, &fresh, "subtree_unfit step=1");
    rt.update(|s, tx| { tx.instant(); s.tick = 2; });
    rt.frame(2.0 / 60.0);
    assert!(rt.core().paint.keep.or_init().recs[ki].kept_copy(), "dirty keepable subtree must reuse on next frame");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn set_inst_end_relocation_clears_kept_copy_chain_and_blocks_zero_delta_copy() {
    let mut extras = Vec::new();
    let mut r = PaintRec { id: NodeId(1), inst_start: 10, subtree_len: 1, ..PaintRec::default() };
    r.store_ranges(&mut extras, [[0, 1], [0, 0], [0, 0], [0, 0], [0, 0], [0, 0], [0, 0]], 0, 12);
    assert!(!r.set_inst_end(&mut extras, 20));
    assert!(r.set_inst_end(&mut extras, 10 + u32::from(INST_LEN_OVERFLOW)));
    assert!(!r.set_inst_end(&mut extras, 10 + u32::from(INST_LEN_OVERFLOW) + 5));
    let sib_before = PaintRec { id: NodeId(2), extra_base_and_slot: 0, range_mask: RANGE_HITS, ..PaintRec::default() };
    assert!(check_kept_subtree_extras_span(&[r, sib_before], r, extras.len()).is_none(), "hi == lo must be rejected");

    #[derive(Clone, Default)]
    struct State { tick: u32 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        let tf = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
        col().key("root").size(200.0, 160.0)
            .child(el().key("tick").size(10.0, 10.0).fill(tf))
            .child(crate::memo("outer", (), move || col().key("outer").size(100.0, 80.0).hit()
                .child(col().key("wrap").size(80.0, 60.0).hit()
                    .child(el().key("leaf-a").size(20.0, 10.0).fill(Color::WHITE).hit())
                    .child(el().key("leaf-b").size(20.0, 10.0).fill(Color::WHITE).hit())
                    .child(text("T").key("lbl").font(font).color(Color::WHITE)))))
            .child(crate::memo("sib", (), || el().key("sib").size(20.0, 10.0).fill(Color::WHITE).hit()))
    }
    let mut rt = Runtime::new(State::default(), view, (200.0, 160.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    rt.update(|s, tx| { tx.instant(); s.tick = 1; });
    rt.frame(1.0 / 60.0);
    let idx = |k: &str| rt.core().tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap();
    let (ri, oi, wi, lai, lbi, si) = (idx("root"), idx("outer"), idx("wrap"), idx("leaf-a"), idx("leaf-b"), idx("sib"));
    let (o_end, w_end, s_end, wrap_base0) = {
        let k = rt.core().paint.keep.or_init();
        for &n in &[oi, wi, lai, lbi, si] { assert!(k.recs[n].kept_copy(), "node {n} must be kept_copy"); }
        assert_eq!(k.recs[lai].range_mask & RANGE_GLYPHS, 0);
        assert_ne!(k.recs[wi].range_mask & RANGE_GLYPHS, 0);
        assert_ne!(k.recs[oi].range_mask & RANGE_GLYPHS, 0);
        (k.recs[oi].end_from(oi), k.recs[wi].end_from(wi), k.recs[si].end_from(si), k.recs[wi].extra_base())
    };
    rt.core_mut().apply_keep_leaf_splice(lai, 2, &[], 1, Default::default());
    assert!(rt.core().paint.keep.or_init().recs[oi].kept_copy() && rt.core().paint.keep.or_init().recs[wi].kept_copy());
    rt.core_mut().apply_keep_leaf_splice(lai, i32::from(INST_LEN_OVERFLOW) as isize, &[], 2, Default::default());
    let k = rt.core().paint.keep.or_init();
    assert!(!k.recs[lai].kept_copy() && !k.recs[wi].kept_copy() && !k.recs[oi].kept_copy() && !k.recs[ri].kept_copy());
    assert!(k.recs[lbi].kept_copy() && k.recs[si].kept_copy(), "untouched sibling records stay kept_copy");
    assert_eq!(k.recs[wi].extra_base(), wrap_base0);
    assert!(k.recs[lai].extra_base() > k.recs[si].extra_base());
    assert!(check_kept_subtree_extras_span(&k.recs[wi..w_end], k.recs[wi], k.rec_extras.len()).is_some_and(|(lo, hi)| hi > lo));
    let (mut noop_recs, mut noop_ex) = (vec![PaintRec::default(); o_end - oi], Vec::new());
    assert!(!check_copy_zero_delta_recs(&k.recs[oi..o_end], &mut noop_recs, &k.rec_extras, &mut noop_ex, k.recs[oi].range_mask, k.recs[oi].kept_copy()));
    assert!(noop_ex.is_empty());
    let mut sib_recs = vec![PaintRec::default(); s_end - oi];
    assert!(!check_copy_zero_delta_recs(&k.recs[oi..s_end], &mut sib_recs, &k.rec_extras, &mut noop_ex, k.recs[oi].range_mask | k.recs[si].range_mask, k.recs[oi].kept_copy() && k.recs[si].kept_copy()));
    let r_out = k.recs[oi];
    let starts = r_out.extra_starts(&k.rec_extras);
    let bases: KeepBases = [r_out.inst_start as usize, starts[0] as usize, starts[1] as usize, starts[2] as usize, starts[3] as usize, starts[4] as usize, starts[5] as usize, starts[6] as usize];
    let deltas = reclip::RebaseDeltas::new(r_out.inst_start, starts, bases, oi, oi);
    let (mut comp_recs, mut comp_ex) = (vec![PaintRec::default(); o_end - oi], Vec::new());
    for (dst, &p) in comp_recs.iter_mut().zip(&k.recs[oi..o_end]) { *dst = p.rebase_with_deltas(&deltas, &k.rec_extras, &mut comp_ex, p.parent_slot, p.inh, true); }
    let (mut bulk_recs, mut bulk_ex) = (vec![PaintRec::default(); o_end - oi], Vec::new());
    assert!(check_copy_zero_delta_recs(&comp_recs, &mut bulk_recs, &comp_ex, &mut bulk_ex, comp_recs[0].range_mask, true));
    for (a, b) in bulk_recs.iter().zip(&comp_recs) { assert_eq!((a.inst(&bulk_ex), a.hits(&bulk_ex), a.glyphs(&bulk_ex)), (b.inst(&comp_ex), b.hits(&comp_ex), b.glyphs(&comp_ex))); }
}
