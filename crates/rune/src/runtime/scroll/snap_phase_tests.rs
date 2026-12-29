use super::*;
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Tx, col, el, row, text};

fn edges(id: NodeId, top: f64, bottom: f64) -> Option<TailEdges> {
    Some(TailEdges { id, top, bottom })
}

#[test]
fn snap_phase_absorbs_pinned_commit_reflow_and_preserves_effective_phase() {
    let tail = NodeId(42);
    for scale in [1.25f32, 1.5, 1.75] {
        let mut sp = SnapPhase::default();
        let p0 = sp.step(SnapEvent::Paint {
            commit_gen: 1, drawn: 300.0, exact: 300.0, pinned: true, tail: edges(tail, 400.0, 440.0),
            tail_settled: true, virtual_before: 0.0, scale,
        });
        assert_eq!(p0, 0.0);
        let eff0 = (-300.0 * scale + p0).rem_euclid(1.0);
        // Synchronous reflow above shifts both tail and drawn by +21 pt.
        let p1 = sp.step(SnapEvent::Paint {
            commit_gen: 2, drawn: 321.0, exact: 321.0, pinned: true, tail: edges(tail, 421.0, 461.0),
            tail_settled: true, virtual_before: 0.0, scale,
        });
        let eff1 = (-321.0 * scale + p1).rem_euclid(1.0);
        assert!((eff1 - eff0).abs() < 1e-3, "scale {scale}: effective phase drifted {eff0} -> {eff1}");
        // Pure animation frame (Still) keeps phase constant and updates drawn.
        assert!(!sp.needs_sample(2, true, scale));
        assert_eq!(sp.step(SnapEvent::Still { drawn: 321.5, exact: 321.5 }), p1);
    }
}

#[test]
fn snap_phase_does_not_double_count_anchor_shift_followed_by_pin() {
    let tail = NodeId(9);
    let mut sp = SnapPhase::default();
    let _ = sp.step(SnapEvent::Paint {
        commit_gen: 1, drawn: 200.0, exact: 200.0, pinned: false, tail: edges(tail, 500.0, 540.0),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    let _ = sp.step(SnapEvent::AnchorShift(21.0));
    let p1 = sp.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 221.0, exact: 221.0, pinned: true, tail: edges(tail, 521.0, 561.0),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    // 21 * 1.25 = 26.25 -> +0.25 px phase (not +0.50 from double counting).
    assert!((p1 - 0.25).abs() < 1e-4, "expected 0.25 px, got {p1}");
    assert_eq!(sp.step(SnapEvent::Concealed), 0.0);
}

#[test]
fn snap_phase_cancels_virtual_window_slide_and_resets_on_scale_change() {
    let tail = NodeId(7);
    let mut sp = SnapPhase::default();
    let p0 = sp.step(SnapEvent::Paint {
        commit_gen: 1, drawn: 300.0, exact: 300.0, pinned: true, tail: edges(tail, 500.0, 540.0),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    assert_eq!(p0, 0.0);
    // Virtual window slides by +149 pt (+186.25 px); drawn and tail.target[1] stay fixed.
    let p1 = sp.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 300.0, exact: 300.0, pinned: true, tail: edges(tail, 500.0, 540.0),
        tail_settled: true, virtual_before: 149.0, scale: 1.25,
    });
    let eff = ((149.0f32 - 300.0) * 1.25 + p1).rem_euclid(1.0);
    let base = (-300.0f32 * 1.25).rem_euclid(1.0);
    assert!((eff - base).abs() < 1e-3, "window slide drifted phase: {base} -> {eff}");
    // Unsettled growth commit does not leave stale tail Y for the next commit.
    let mut sp_u = SnapPhase::default();
    let _ = sp_u.step(SnapEvent::Paint {
        commit_gen: 1, drawn: 300.0, exact: 300.0, pinned: true, tail: edges(tail, 400.0, 440.0),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    let _ = sp_u.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 300.0, exact: 300.0, pinned: true, tail: edges(tail, 450.0, 490.0),
        tail_settled: false, virtual_before: 0.0, scale: 1.25,
    });
    assert!(sp_u.needs_sample(2, true, 1.25), "unsettled anchor must keep sampling until settled");
    // Animation settles on same commit_gen=2 at drawn=350, tail=450: absorbs the +50 pt (+62.5 px)
    // compensated reflow from the pre-animation settled baseline (#4527).
    let p_settle = sp_u.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 350.0, exact: 350.0, pinned: true, tail: edges(tail, 450.0, 490.0),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    assert_eq!(p_settle, -0.5);
    // Next commit: viewport shrinks +20 pt with NO content reflow (tail stays 450, drawn=370).
    let p_after = sp_u.step(SnapEvent::Paint {
        commit_gen: 3, drawn: 370.0, exact: 370.0, pinned: true, tail: edges(tail, 450.0, 490.0),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    assert_eq!(p_after, p_settle, "must not falsely absorb after unsettled growth settled");

    // Scale change resets phase to 0.
    let p2 = sp.step(SnapEvent::Paint {
        commit_gen: 3, drawn: 300.0, exact: 300.0, pinned: true, tail: edges(tail, 500.0, 540.0),
        tail_settled: true, virtual_before: 149.0, scale: 2.0,
    });
    assert_eq!(p2, 0.0);
}

#[test]
fn pinned_growth_stack_rows_and_text_stay_pixel_stable_across_reflow() {
    struct St {
        pane_w: f32,
        next_w: f32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let mut stack = col()
            .key("stack")
            .w_full()
            .whole_rows()
            .growth(GrowthSpec::default())
            .child(
                col().key("above").w_full().child(
                    text("Long message above that wraps across multiple lines as the split pane divider drags left and right across the window width.")
                        .wrap()
                        .color(Color::WHITE),
                ),
            );
        for i in 0..8 {
            stack = stack.child(
                row()
                    .key(format!("r{i}"))
                    .w_full()
                    .h(28.0)
                    .center_y()
                    .child(text("Ran 2 commands").color(Color::WHITE))
                    .child(el().key(format!("u{i}")).pin(Some(0.0), None, Some(0.0), Some(1.0)).h(1.0).fill(Color::WHITE)),
            );
        }
        el().w_full()
            .h_full()
            .child(
                col()
                    .key("pane")
                    .w(st.pane_w)
                    .h_full()
                    .paint_contained([0.0, 45.0])
                    .pt(45.0)
                    .child(
                        col()
                            .key("scroll")
                            .w_full()
                            .grow(1.0)
                            .shrink()
                            .scroll(ScrollSpec { stick_bottom: true })
                            .child(stack),
                    ),
            )
            .child(el().key("resize").absolute(0.0, 0.0).size(10.0, 10.0).on_press(|s: &mut St, tx: &mut Tx| {
                tx.instant();
                s.pane_w = s.next_w;
            }))
    }

    for scale in [1.25f32, 1.5, 1.75] {
        let mut rt = Runtime::new(St { pane_w: 220.0, next_w: 220.0 }, view, (400.0, 260.0), Env::new(true, scale));
        rt.frame(0.0);
        let r0_top = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("r0")).unwrap().rect[1] * scale - 2.0;
        let row_glyph_ys = |rt: &Runtime<St>| -> Vec<f32> {
            rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.rect[1] >= r0_top).map(|i| i.rect[1]).collect()
        };
        let row_rect_ys = |rt: &Runtime<St>| -> Vec<f32> {
            rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0 && i.rect[1] >= r0_top).map(|i| i.rect[1]).collect()
        };
        let base_glyphs = row_glyph_ys(&rt);
        let base_rects = row_rect_ys(&rt);
        assert!(!base_glyphs.is_empty());
        assert!(!base_rects.is_empty());

        for w in [200.0, 180.0, 160.0, 140.0, 170.0, 210.0, 260.0, 320.0, 220.0] {
            rt.state.next_w = w;
            rt.pointer_down(5.0, 5.0);
            rt.pointer_up(5.0, 5.0);
            rt.frame(1.0 / 60.0);
            assert_eq!(row_glyph_ys(&rt), base_glyphs, "scale {scale} pane_w {w}: glyphs bounced");
            assert_eq!(row_rect_ys(&rt), base_rects, "scale {scale} pane_w {w}: rects bounced");
        }
    }
}

#[test]
fn non_growth_wrapped_column_stays_pixel_stable_across_reflow() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct St {
        pane_w: f32,
        next_w: f32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let mut inner = col().key("wrap").w_full().px(12.0).child(
            col().key("above").w_full().child(
                text("Long message above inside a plain wrapper column with no growth stack that wraps across several lines when resized.")
                    .wrap()
                    .color(Color::WHITE),
            ),
        );
        for i in 0..8 {
            inner = inner.child(
                row().key(format!("r{i}")).w_full().h(28.0).center_y().child(text("Stable row").color(Color::WHITE)),
            );
        }
        el().w_full()
            .h_full()
            .child(
                col()
                    .key("pane")
                    .w(st.pane_w)
                    .h_full()
                    .paint_contained([0.0, 45.0])
                    .pt(45.0)
                    .child(
                        col()
                            .key("scroll")
                            .w_full()
                            .grow(1.0)
                            .shrink()
                            .scroll(ScrollSpec { stick_bottom: true })
                            .child(inner),
                    ),
            )
            .child(el().key("resize").absolute(0.0, 0.0).size(10.0, 10.0).on_press(|s: &mut St, tx: &mut Tx| {
                tx.instant();
                s.pane_w = s.next_w;
            }))
    }

    for scale in [1.25f32, 1.5] {
        let mut rt = Runtime::new(St { pane_w: 220.0, next_w: 220.0 }, view, (400.0, 260.0), Env::new(true, scale));
        rt.frame(0.0);
        let r0_top = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("r0")).unwrap().rect[1] * scale - 2.0;
        let ys = |rt: &Runtime<St>| -> Vec<f32> {
            rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.rect[1] >= r0_top).map(|i| i.rect[1]).collect()
        };
        let base = ys(&rt);
        assert!(!base.is_empty());
        for w in [190.0, 150.0, 260.0, 220.0] {
            rt.state.next_w = w;
            rt.pointer_down(5.0, 5.0);
            rt.pointer_up(5.0, 5.0);
            rt.frame(1.0 / 60.0);
            assert_eq!(ys(&rt), base, "scale {scale} pane_w {w}: wrapped non-growth rows bounced");
        }
    }
}

#[test]
fn sticky_top_header_stays_flush_with_viewport_top_after_reflow() {
    struct St {
        pane_w: f32,
        next_w: f32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let mut section = col()
            .key("sec")
            .w_full()
            .child(
                el().key("sticky-hdr")
                    .w_full()
                    .h(28.0)
                    .fill(Color::WHITE)
                    .sticky_top(0.0),
            )
            .child(
                col().key("above").w_full().child(
                    text("Long message inside the sticky section that wraps across several lines when the pane narrows and widens.")
                        .wrap()
                        .color(Color::WHITE),
                ),
            );
        for i in 0..12 {
            section = section.child(el().key(format!("r{i}")).w_full().h(28.0));
        }
        el().w_full()
            .h_full()
            .child(
                col()
                    .key("pane")
                    .w(st.pane_w)
                    .h_full()
                    .paint_contained([0.0, 45.0])
                    .pt(45.0)
                    .child(
                        col()
                            .key("scroll")
                            .w_full()
                            .grow(1.0)
                            .shrink()
                            .scroll(ScrollSpec { stick_bottom: true })
                            .child(section),
                    ),
            )
            .child(el().key("resize").absolute(0.0, 0.0).size(10.0, 10.0).on_press(|s: &mut St, tx: &mut Tx| {
                tx.instant();
                s.pane_w = s.next_w;
            }))
    }

    for scale in [1.25f32, 1.5] {
        let mut rt = Runtime::new(St { pane_w: 220.0, next_w: 220.0 }, view, (400.0, 260.0), Env::new(true, scale));
        rt.frame(0.0);
        let want_top = (45.0 * scale + 0.5).floor();
        let header_top = |rt: &Runtime<St>| {
            rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).unwrap().rect[1]
        };
        assert_eq!(header_top(&rt), want_top);
        for w in [180.0, 140.0, 260.0] {
            rt.state.next_w = w;
            rt.pointer_down(5.0, 5.0);
            rt.pointer_up(5.0, 5.0);
            rt.frame(1.0 / 60.0);
            assert_eq!(header_top(&rt), want_top, "scale {scale} pane_w {w}: sticky header slit above viewport top");
        }
    }
}

#[test]
fn paint_keep_scroll_shift_still_hits_after_reflow_at_fractional_scales() {
    struct St {
        pane_w: f32,
        next_w: f32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let mut stack = col()
            .key("stack")
            .w_full()
            .whole_rows()
            .growth(GrowthSpec::default())
            .child(
                col().key("above").w_full().child(
                    text("Long message above that wraps across multiple lines as the split pane divider drags left and right across the window width.")
                        .wrap()
                        .color(Color::WHITE),
                ),
            );
        for i in 0..40 {
            stack = stack.child(
                row().key(format!("r{i}")).w_full().h(28.0).center_y().child(text(format!("Row {i}")).color(Color::WHITE)),
            );
        }
        el().w_full()
            .h_full()
            .child(
                col()
                    .key("pane")
                    .w(st.pane_w)
                    .h_full()
                    .paint_contained([0.0, 45.0])
                    .pt(45.0)
                    .child(
                        col()
                            .key("scroll")
                            .w_full()
                            .grow(1.0)
                            .shrink()
                            .scroll(ScrollSpec { stick_bottom: true })
                            .child(stack),
                    ),
            )
            .child(el().key("resize").absolute(0.0, 0.0).size(10.0, 10.0).on_press(|s: &mut St, tx: &mut Tx| {
                tx.instant();
                s.pane_w = s.next_w;
            }))
    }

    for scale in [1.25f32, 1.5, 1.75] {
        let mut rt = Runtime::new(St { pane_w: 220.0, next_w: 150.0 }, view, (400.0, 300.0), Env::new(true, scale));
        rt.frame(0.0);
        // Trigger reflow so SnapPhase becomes non-zero.
        rt.pointer_down(5.0, 5.0);
        rt.pointer_up(5.0, 5.0);
        rt.frame(1.0 / 60.0);
        let phase_active = rt.core().scroll.scrolls.values().any(|st| {
            matches!(st.snap_phase, SnapPhase::Active { phase_px, .. } if wrap_phase_px(phase_px) != 0.0)
        });
        assert!(phase_active, "scale {scale}: reflow did not produce a non-zero SnapPhase");
        // Now scroll upward across several frames and confirm PaintKeep scroll-shift fast path hits
        // with zero debug verify mismatches.
        let mut max_kept = 0usize;
        for step in 0..8 {
            rt.wheel(100.0, 150.0, 2.0);
            rt.frame(1.0 / 60.0);
            max_kept = max_kept.max(rt.paint_keep_last_kept());
            assert_eq!(rt.paint_keep_mismatches(), 0, "scale {scale} step {step}: PaintKeep mismatch after reflow");
        }
        assert!(max_kept > 0, "scale {scale}: PaintKeep scroll-shift fast path regressed after reflow");
    }
}

#[test]
fn detached_virtual_list_stays_pixel_stable_when_rows_above_reflow() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct St {
        top_h: f32,
        next_h: f32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let top_h = st.top_h;
        let stack = col()
            .key("stack")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(2.0, 1.75)
            .virtual_rows(
                60,
                28.0,
                |_: &St, i| format!("r{i}").into(),
                move |_: &St, i| {
                    // Single mounted overscan row (row 35, above the scrolled viewport) changes height
                    // by an odd number of points so delta * scale is strictly fractional at 1.25× & 1.5×.
                    let h = if i == 35 { top_h } else { 28.0 };
                    row().w_full().h(h).center_y().child(text(format!("Row {i}")).color(Color::WHITE))
                },
            );
        el().w_full()
            .h_full()
            .child(
                col()
                    .key("pane")
                    .w(300.0)
                    .h_full()
                    .paint_contained([0.0, 45.0])
                    .pt(45.0)
                    .child(
                        col()
                            .key("scroll")
                            .w_full()
                            .grow(1.0)
                            .shrink()
                            .scroll(ScrollSpec { stick_bottom: true })
                            .child(stack),
                    ),
            )
            .child(el().key("reflow").absolute(0.0, 0.0).size(10.0, 10.0).on_press(|s: &mut St, tx: &mut Tx| {
                tx.instant();
                s.top_h = s.next_h;
            }))
    }

    for scale in [1.25f32, 1.5] {
        let mut rt = Runtime::new(St { top_h: 28.0, next_h: 28.0 }, view, (320.0, 300.0), Env::new(true, scale));
        rt.frame(0.0);
        // Scroll up so row 35 sits in mounted overscan just above the visible viewport.
        rt.wheel(150.0, 150.0, 6.0);
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        let scroll_off = |rt: &Runtime<St>| rt.core().scroll.scrolls.values().next().unwrap().offset;
        let off0 = scroll_off(&rt);
        let glyph_ys = |rt: &Runtime<St>| -> Vec<f32> {
            rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).map(|i| i.rect[1]).collect()
        };
        let base = glyph_ys(&rt);
        assert!(!base.is_empty());
        let mut saw_shift = false;
        for h in [49.0, 70.0, 35.0, 28.0] {
            rt.state.next_h = h;
            rt.pointer_down(5.0, 5.0);
            rt.pointer_up(5.0, 5.0);
            rt.frame(1.0 / 60.0);
            if (scroll_off(&rt) - off0).abs() > 1.0 {
                saw_shift = true;
            }
            assert_eq!(glyph_ys(&rt), base, "scale {scale} top_h {h}: detached virtual rows bounced");
        }
        assert!(saw_shift, "scale {scale}: row 35 resize did not trigger detached anchor shift");
    }
}

#[test]
fn snap_phase_does_not_ratchet_across_repeated_fractional_pinned_reflows() {
    let tail = NodeId(42);
    for scale in [1.0f32, 1.1, 1.25, 1.375, 1.5, 1.6, 1.75, 1.8, 1.875, 2.0] {
        let mut sp = SnapPhase::default();
        let base_off = 1366.375f32;
        let base_y = 1644.25f32;
        let d0 = grid(base_off, scale);
        let base_off64 = f64::from(base_off);
        let base_y64 = f64::from(base_y);
        let p0 = sp.step(SnapEvent::Paint {
            commit_gen: 1, drawn: d0, exact: base_off64, pinned: true,
            tail: edges(tail, base_y64, base_y64 + 32.125),
            tail_settled: true, virtual_before: 220.0, scale,
        });
        assert_eq!(p0, 0.0);
        let base_rigid = crate::runtime::paint::pixel_snap::quantize_px((-d0 + 220.0) * scale + p0);
        let base_frac = base_rigid.rem_euclid(1.0);

        // 100 incremental 0.5 pt growths followed by 100 incremental 0.5 pt shrinks.
        let mut h = 0.0f32;
        let mut commit_gen = 1u64;
        for delta in std::iter::repeat_n(0.5f32, 100).chain(std::iter::repeat_n(-0.5f32, 100)) {
            h += delta;
            commit_gen += 1;
            let h64 = f64::from(h);
            let d = grid(base_off + h, scale);
            let p = sp.step(SnapEvent::Paint {
                commit_gen, drawn: d, exact: base_off64 + h64, pinned: true,
                tail: edges(tail, base_y64 + h64, base_y64 + h64 + 32.125),
                tail_settled: true, virtual_before: 220.0, scale,
            });
            let rigid = crate::runtime::paint::pixel_snap::quantize_px((-d + 220.0) * scale + p);
            let frac = rigid.rem_euclid(1.0);
            assert_eq!(
                frac, base_frac,
                "scale {scale} commit_gen {commit_gen} h {h}: rigid phase drifted {base_frac} -> {frac} (p={p})"
            );
        }

        // Mixed reflow (+20 pt) + real viewport shrink (+10 pt => drawn +30 pt) still absorbs only +20 pt.
        let h64 = f64::from(h);
        let before_drawn = grid(base_off + h, scale);
        let p_before = sp.step(SnapEvent::Still { drawn: f64::from(before_drawn), exact: base_off64 + h64 });
        let after_drawn = grid(base_off + h + 30.0, scale);
        let p_mixed = sp.step(SnapEvent::Paint {
            commit_gen: commit_gen + 1, drawn: after_drawn, exact: base_off64 + h64 + 30.0, pinned: true,
            tail: edges(tail, base_y64 + h64 + 20.0, base_y64 + h64 + 52.125),
            tail_settled: true, virtual_before: 220.0, scale,
        });
        let want = wrap_phase_px(f64::from(p_before) + 20.0 * f64::from(scale));
        assert!(
            (p_mixed - want).abs() <= 1.0 / 64.0 + 1e-6,
            "scale {scale}: mixed reflow + viewport shrink absorbed wrong phase ({p_mixed} vs {want})"
        );
    }
}

#[test]
fn snap_phase_anchor_shift_telescopes_with_quantized_drawn_at_fractional_scales() {
    let tail = NodeId(11);
    for scale in [1.1f32, 1.6, 1.8] {
        let mut sp = SnapPhase::default();
        let base_off = 1366.375f32;
        let base_y = 1644.25f32;
        let d0 = grid(base_off, scale);
        let base_off64 = f64::from(base_off);
        let base_y64 = f64::from(base_y);
        let _ = sp.step(SnapEvent::Paint {
            commit_gen: 1, drawn: d0, exact: base_off64, pinned: false,
            tail: edges(tail, base_y64, base_y64 + 32.125),
            tail_settled: true, virtual_before: 0.0, scale,
        });
        let base_frac = crate::runtime::paint::pixel_snap::quantize_px(-d0 * scale).rem_euclid(1.0);
        let mut h = 0.0f64;
        for step in 1..=50u64 {
            let delta = 0.5;
            h += delta;
            let _ = sp.step(SnapEvent::AnchorShift(delta));
            let d = grid(base_off + h as f32, scale);
            let p = sp.step(SnapEvent::Paint {
                commit_gen: step + 1, drawn: d, exact: base_off64 + h, pinned: false,
                tail: edges(tail, base_y64 + h, base_y64 + h + 32.125),
                tail_settled: true, virtual_before: 0.0, scale,
            });
            let frac = crate::runtime::paint::pixel_snap::quantize_px(-d * scale + p).rem_euclid(1.0);
            assert_eq!(frac, base_frac, "scale {scale} step {step}: anchor shift phase drifted");
        }
    }
}

#[test]
fn pinned_virtual_growth_list_keeps_unchanged_glyph_pixel_y_across_incremental_updates() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    // Regression test for anomalyco/rune#4256 (reported by @wanwanhhh): incremental spacer updates
    // above unchanged text in a bottom-pinned virtual growth list must not shift glyph device Y by
    // 1 px at fractional scales (especially 1.8x across 9 updates vs 1 update).
    struct State { height: f32, snap: bool }

    fn item(s: &State, i: usize) -> El {
        match i {
            0..=34 => el().h(44.0),
            35 => col().w_full()
                .child(el().h(28.0))
                .child(el().key("changing").h(s.height))
                .child(row().key("title").h(28.0).w_full().center_y()
                    .child(text("Stable older row")))
                .child(col().key("fixed").w_full().child(text("Unchanged detail")))
                .child(el().h(32.0)),
            _ => el().h(32.125),
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = col().key("rows").w_full().pixel_snap(s.snap)
            .growth(GrowthSpec::default()).virtual_rows_append_only().instant_changes()
            .virtual_rows_version(s.height.to_bits())
            .virtual_rows(37, 44.0, |_: &State, i| format!("item-{i}").into(), item);
        col().size(300.0, 420.0).pt(40.25).child(
            col().size(300.0, 310.0).key("viewport")
                .scroll(ScrollSpec::stick_bottom()).child(rows),
        )
    }

    fn sample(r: &Runtime<State>) -> (f32, f32) {
        assert_eq!(r.scroll_at_bottom("viewport"), Some(true));
        let elems = r.elements();
        let fixed = elems.iter().find(|e| e.key.as_deref() == Some("fixed")).unwrap();
        assert!(fixed.visible[3] > 10.0);
        let y = fixed.rect[1];
        let glyph = r.instances.iter().find(|i| {
            i.kind() == Some(crate::render::Kind::Glyph)
                && (y..y + fixed.rect[3]).contains(&((i.rect[1] + i.rect[3] / 2.0) / r.input_scale()))
        }).unwrap();
        (y, glyph.rect[1])
    }

    let check = |scale: f32, snap: bool, heights: &[f32]| -> (f32, f32) {
        let mut r = Runtime::new(State { height: 0.0, snap }, view, (300.0, 420.0), Env::new(true, scale));
        r.frame(0.0);
        r.update(|_, tx| tx.scroll_to_bottom_instant("viewport"));
        for _ in 0..8 { r.frame(1.0 / 120.0); }
        let before = sample(&r);
        let mut last = before;
        for &height in heights {
            r.update(move |s, _| s.height = height);
            r.frame(0.0);
            let after = sample(&r);
            assert!(
                (after.0 - before.0).abs() < 0.03125,
                "scale {scale} snap={snap} h={height}: layout Y drifted {} -> {}",
                before.0, after.0
            );
            assert_eq!(
                after.1, before.1,
                "scale {scale} snap={snap} ({} updates) h={height}: glyph device Y shifted {:?} -> {:?}",
                heights.len(), last, after
            );
            assert_eq!(r.paint_keep_mismatches(), 0, "scale {scale} h={height}: PaintKeep mismatch");
            last = after;
        }
        last
    };

    let heights = [1.0, 1.5, 2.0, 2.5, 3.5, 4.0, 4.5, 5.0, 5.5];
    for scale in [1.0f32, 1.25, 1.5, 1.75, 1.8, 2.0] {
        let multi = check(scale, true, &heights);
        let single = check(scale, true, &[5.5]);
        assert_eq!(multi.1, single.1, "scale {scale}: 9-update glyph Y ({}) != 1-update ({})", multi.1, single.1);
    }
    let _ = check(1.8, false, &heights);

    // Extended incremental sequence at non-dyadic scales verifies zero long-run drift.
    let long: Vec<f32> = (1..=40).map(|k| k as f32 * 0.5).collect();
    for scale in [1.1f32, 1.6, 1.8] {
        let _ = check(scale, true, &long);
    }
}

#[test]
fn unchanged_suffix_in_last_virtual_row_keeps_its_glyph_positions() {
    // Regression test for anomalyco/rune#4260 (reported by @wanwanhhh): changing an earlier child
    // inside the last virtual row (nested = true) leaves the row's top edge fixed while its bottom
    // edge and unchanged trailing children shift by the scroll correction. Both nested = true (36
    // rows) and nested = false (37 rows with fixed footer) must keep all 29 glyph rects identical
    // across stepped growth/shrink sequences and match the single-update path.
    struct State { height: f32, nested: bool }

    fn item(s: &State, i: usize) -> El {
        match i {
            0..=34 => el().h(44.),
            35 => col().w_full()
                .child(el().h(28.))
                .child(el().key("changing").h(s.height))
                .child(row().key("title").h(28.).w_full().center_y()
                    .child(text("Stable older row")))
                .child(col().key("fixed").w_full().child(text("Unchanged detail")))
                .child(el().h(if s.nested { 64.125 } else { 32. })),
            _ => el().h(32.125),
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = col().key("rows").w_full()
            .growth(GrowthSpec::default()).virtual_rows_append_only().instant_changes()
            .virtual_rows_version(s.height.to_bits())
            .virtual_rows(if s.nested { 36 } else { 37 }, 44.,
                |_: &State, i| format!("item-{i}").into(), item);
        col().size(300., 420.).pt(40.25).child(
            col().size(300., 310.).key("viewport")
                .scroll(ScrollSpec::stick_bottom()).child(rows),
        )
    }

    fn run(nested: bool, heights: &[f32]) -> Vec<(f32, Vec<[f32; 4]>)> {
        let mut rt = Runtime::new(
            State { height: 0., nested }, view, (300., 420.), Env::new(true, 1.8),
        );
        rt.frame(0.);
        rt.update(|_, tx| tx.scroll_to_bottom_instant("viewport"));
        for _ in 0..8 { rt.frame(1. / 120.); }
        let sample = |rt: &Runtime<State>| {
            assert_eq!(rt.scroll_at_bottom("viewport"), Some(true));
            let elements = rt.elements();
            let fixed = elements.iter().find(|e| e.key.as_deref() == Some("fixed")).unwrap();
            assert!(fixed.visible[3] > 10.);
            let glyphs = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
                .map(|i| i.rect).collect::<Vec<_>>();
            assert_eq!(glyphs.len(), 29);
            assert_eq!(rt.paint_keep_mismatches(), 0, "nested={nested}: PaintKeep mismatch");
            (fixed.rect[1], glyphs)
        };
        let mut out = vec![sample(&rt)];
        for &height in heights {
            rt.update(move |s, _| s.height = height);
            rt.frame(0.);
            out.push(sample(&rt));
        }
        out
    }

    let mut differences = Vec::new();
    for nested in [true, false] {
        let direct = run(nested, &[5.5]);
        let heights: &[f32] = if nested {
            &[1., 1.5, 2., 2.5, 3.5, 4., 4.5, 5., 5.5, 4., 0., 5.5]
        } else {
            &[1., 1.5, 2., 2.5, 3.5, 4., 4.5, 5., 5.5]
        };
        let steps = run(nested, heights);
        for (step, (y, glyphs)) in steps.iter().enumerate() {
            assert!((y - steps[0].0).abs() < 0.03125);
            let reference = &direct[1].1;
            if glyphs != reference {
                let count = glyphs.iter().zip(reference).filter(|(a, b)| a != b).count();
                differences.push((nested, step, count));
            }
        }
    }
    assert!(differences.is_empty(), "(nested, step, shifted glyphs): {differences:?}");
}

#[test]
fn snap_phase_absorbs_tail_row_internal_growth_and_ignores_uncancelled_reshape() {
    let tail = NodeId(77);
    for scale in [1.0f32, 1.1, 1.25, 1.5, 1.6, 1.8, 2.0] {
        let mut sp = SnapPhase::default();
        let base_off = 1366.375f64;
        let top = 1500.0f64;
        let base_bottom = 1676.375f64;
        let d0 = grid(base_off as f32, scale);
        let p0 = sp.step(SnapEvent::Paint {
            commit_gen: 1, drawn: d0, exact: base_off, pinned: true,
            tail: edges(tail, top, base_bottom),
            tail_settled: true, virtual_before: 220.0, scale,
        });
        let base_frac = crate::runtime::paint::pixel_snap::quantize_px((-d0 + 220.0) * scale + p0).rem_euclid(1.0);

        // Tail row grows and shrinks internally: top stays fixed while bottom tracks exact offset.
        let mut h = 0.0f64;
        let mut commit_gen = 1u64;
        for delta in std::iter::repeat_n(0.5, 40).chain(std::iter::repeat_n(-0.5, 40)) {
            h += delta;
            commit_gen += 1;
            let exact = base_off + h;
            let d = grid(exact as f32, scale);
            let p = sp.step(SnapEvent::Paint {
                commit_gen, drawn: d, exact, pinned: true,
                tail: edges(tail, top, base_bottom + h),
                tail_settled: true, virtual_before: 220.0, scale,
            });
            let frac = crate::runtime::paint::pixel_snap::quantize_px((-d + 220.0) * scale + p).rem_euclid(1.0);
            assert_eq!(frac, base_frac, "scale {scale} commit_gen {commit_gen} h {h}: internal tail growth drifted phase");
        }

        // Combined reflow above (+2.5) + internal tail growth (+3.0) with scroll (+5.5) cancels bottom.
        commit_gen += 1;
        let exact_both = base_off + 5.5;
        let d_both = grid(exact_both as f32, scale);
        let p_both = sp.step(SnapEvent::Paint {
            commit_gen, drawn: d_both, exact: exact_both, pinned: true,
            tail: edges(tail, top + 2.5, base_bottom + 5.5),
            tail_settled: true, virtual_before: 220.0, scale,
        });
        let frac_both = crate::runtime::paint::pixel_snap::quantize_px((-d_both + 220.0) * scale + p_both).rem_euclid(1.0);
        assert_eq!(frac_both, base_frac, "scale {scale}: combined above+internal growth drifted phase");

        // Internal growth (+20) with independent viewport shrink (+10 => scroll +30) does NOT cancel
        // either edge and edges did not translate together, so phase stays unchanged.
        commit_gen += 1;
        let exact_mixed = exact_both + 30.0;
        let d_mixed = grid(exact_mixed as f32, scale);
        let p_mixed = sp.step(SnapEvent::Paint {
            commit_gen, drawn: d_mixed, exact: exact_mixed, pinned: true,
            tail: edges(tail, top + 2.5, base_bottom + 5.5 + 20.0),
            tail_settled: true, virtual_before: 220.0, scale,
        });
        assert_eq!(p_mixed, p_both, "scale {scale}: uncancelled internal reshape should not alter phase");
    }
}

fn pinned_fold_compare(
    initial_fold: f32,
    initial_bottom: f32,
    final_fold: f32,
    final_bottom: f32,
    scale: f32,
) -> (f32, f32, Vec<[f32; 4]>, Vec<[f32; 4]>) {
    #[derive(Default)]
    struct State { fold: f32, bottom: f32 }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = col()
            .w_full()
            .pb(s.bottom)
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_rows_append_only()
            .virtual_rows_version(s.fold.to_bits())
            .virtual_rows(
                36,
                44.,
                |_: &State, i| format!("row-{i}").into(),
                |s: &State, i| match i {
                    0..=33 => el().h(44.),
                    34 => el().h(44. + s.fold),
                    _ => col()
                        .w_full()
                        .child(el().h(56.))
                        .child(col().key("fixed").w_full().child(text("Unchanged detail")))
                        .child(el().h(64.125)),
                },
            );
        col().size(300., 420.).pt(40.25).child(
            col().size(300., 310.).key("viewport").scroll(ScrollSpec::stick_bottom()).child(rows),
        )
    }

    let make_rt = || {
        let mut rt = Runtime::new(
            State { fold: final_fold, bottom: initial_bottom },
            view,
            (300., 420.),
            Env::new(true, scale),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.);
        rt.update(|_, tx| tx.scroll_to_bottom_instant("viewport"));
        for _ in 0..8 { rt.frame(1. / 120.); }
        rt
    };
    let set = |rt: &mut Runtime<State>, fold: f32, bottom: f32| {
        rt.update(move |s, _| *s = State { fold, bottom });
        rt.frame(0.);
    };
    let snapshot = |rt: &Runtime<State>| -> (f32, Vec<[f32; 4]>) {
        assert_eq!(rt.scroll_at_bottom("viewport"), Some(true));
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let elements = rt.elements();
        let fixed = elements.iter().find(|e| e.key.as_deref() == Some("fixed")).unwrap();
        assert!(fixed.visible[3] > 10.);
        let glyphs: Vec<_> = rt.instances.iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .map(|i| i.rect)
            .collect();
        assert_eq!(glyphs.len(), 15);
        (fixed.rect[1], glyphs)
    };

    let (mut control, mut folded) = (make_rt(), make_rt());
    set(&mut folded, initial_fold, initial_bottom);
    let before = snapshot(&control);
    let mid = snapshot(&folded);
    assert!(
        (before.0 - mid.0).abs() <= 1.0 / (64.0 * scale) + 1e-4,
        "changing earlier row alone drifted layout Y: {} vs {}",
        before.0, mid.0
    );
    if scale == 1.8 && initial_bottom == 0.0 && final_fold == 0.0 && initial_fold == 8.375 {
        assert_eq!(before, mid, "opening alone must not move the text");
    } else if (before.0 - mid.0).abs() == 0.0 {
        assert_eq!(before.1, mid.1, "changing earlier row alone must not move the text");
    }

    set(&mut control, final_fold, final_bottom);
    set(&mut folded, final_fold, final_bottom);
    let (a, b) = (snapshot(&control), snapshot(&folded));
    assert_eq!(a.0, b.0, "final layout Y must match");
    let db = final_bottom - initial_bottom;
    if db.abs() > 0.25 {
        assert!((before.0 - a.0 - db).abs() < 0.05, "control must follow tail change {db}");
    } else if db == 0.0 {
        assert_eq!(before.0, a.0);
    }
    let changed = a.1.iter().zip(&b.1).filter(|(a, b)| a != b).count();
    eprintln!(
        "scale={scale} fold={initial_fold}->{final_fold} bottom={initial_bottom}->{final_bottom}: layout_y={:.5}/{:.5}, changed={changed}, first_glyph_y={}/{}",
        a.0, b.0, a.1[0][1], b.1[0][1]
    );
    (a.0, b.0, a.1, b.1)
}

#[test]
fn pinned_fold_shrink_only_and_mixed_tail_change_match_control() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    // Regression test for anomalyco/rune#4267 (reported by @wanwanhhh):
    // 1. Shrink only: earlier row closes by 8.375 pt with no tail change.
    let (_, _, ctrl0, fold0) = pinned_fold_compare(8.375, 0.0, 0.0, 0.0, 1.8);
    assert_eq!(ctrl0, fold0, "shrink only shifted glyphs");

    // 2. Shrink + tail growth in the same frame (|G| < |S|, exact repro from #4267).
    let (_, _, ctrl_sg, fold_sg) = pinned_fold_compare(8.375, 0.0, 0.0, 0.5, 1.8);
    assert_eq!(ctrl_sg, fold_sg, "closing an older row during tail growth added paint motion");

    // 3. Shrink + larger tail growth in the same frame (|G| > |S|, reverses sign of delta_exact).
    let (_, _, ctrl_sg_big, fold_sg_big) = pinned_fold_compare(0.5, 0.0, 0.0, 8.375, 1.8);
    assert_eq!(ctrl_sg_big, fold_sg_big, "shrink + larger tail growth shifted glyphs");

    // 4. Opposite sign: earlier row grows while tail shrinks in the same frame (|G| < |S| and |G| > |S|).
    for (fold_from, fold_to, bot_from, bot_to) in [
        (0.0, 8.375, 0.5, 0.0),
        (0.0, 0.5, 8.375, 0.0),
        (0.0, 8.375, 8.375, 0.0),
        (8.375, 0.0, 0.0, 8.375),
    ] {
        let (_, _, c, f) = pinned_fold_compare(fold_from, bot_from, fold_to, bot_to, 1.8);
        assert_eq!(c, f, "fold {fold_from}->{fold_to}, bottom {bot_from}->{bot_to} shifted glyphs");
    }

    // 5. Same-sign mixed reflow across fractional scales (shrink + tail shrink, grow + tail grow).
    for scale in [1.1f32, 1.25, 1.5, 1.6, 1.75, 1.8, 2.0] {
        for (fold_from, fold_to, bot_from, bot_to) in [
            (8.375, 0.0, 0.0, 0.5),
            (0.0, 8.375, 0.5, 0.0),
            (8.375, 0.0, 0.5, 0.0),
            (0.0, 8.375, 0.0, 0.5),
        ] {
            let (_, _, c, f) = pinned_fold_compare(fold_from, bot_from, fold_to, bot_to, scale);
            assert_eq!(c, f, "scale {scale} fold {fold_from}->{fold_to} bottom {bot_from}->{bot_to} shifted glyphs");
        }
    }
}
#[test]
fn snap_phase_mixed_rigid_cycles_leave_zero_residual_and_guard_non_overflow() {
    let tail = NodeId(88);
    for scale in [1.1f32, 1.25, 1.5, 1.6, 1.75, 1.8, 2.0] {
        let mut sp = SnapPhase::default();
        let (mut exact, base_y, mut cg) = (1366.375f64, 1644.25f64, 1u64);
        let _ = sp.step(SnapEvent::Paint {
            commit_gen: cg, drawn: grid(exact as f32, scale), exact, pinned: true,
            tail: edges(tail, base_y, base_y + 120.0), tail_settled: true, virtual_before: 220.0, scale,
        });
        // 40 open (+8.375) then mixed close (-8.375) + tail grow (+0.5) cycles must leave 0 phase.
        for _ in 0..40 {
            cg += 1;
            let open_e = exact + 8.375;
            let _ = sp.step(SnapEvent::Paint {
                commit_gen: cg, drawn: grid(open_e as f32, scale), exact: open_e, pinned: true,
                tail: edges(tail, base_y + 8.375, base_y + 128.375), tail_settled: true, virtual_before: 220.0, scale,
            });
            cg += 1;
            exact += 0.5;
            let p = sp.step(SnapEvent::Paint {
                commit_gen: cg, drawn: grid(exact as f32, scale), exact, pinned: true,
                tail: edges(tail, base_y, base_y + 120.0), tail_settled: true, virtual_before: 220.0, scale,
            });
            assert_eq!(p, 0.0, "scale {scale} cg {cg}: mixed cycle leaked phase {p}");
        }
    }
    // Non-overflowing viewport (exact == 0 on both frames) must not absorb un-scrolled layout shift.
    let mut sp0 = SnapPhase::default();
    let _ = sp0.step(SnapEvent::Paint {
        commit_gen: 1, drawn: 0.0, exact: 0.0, pinned: true,
        tail: edges(tail, 40.0, 80.0), tail_settled: true, virtual_before: 0.0, scale: 1.8,
    });
    let p_no_scroll = sp0.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 0.0, exact: 0.0, pinned: true,
        tail: edges(tail, 48.375, 88.375), tail_settled: true, virtual_before: 0.0, scale: 1.8,
    });
    assert_eq!(p_no_scroll, 0.0, "non-overflowing viewport must not absorb phase");
}

