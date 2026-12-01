use super::*;
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row, text};

#[test]
fn snap_phase_absorbs_pinned_commit_reflow_and_preserves_effective_phase() {
    let tail = NodeId(42);
    for scale in [1.25f32, 1.5, 1.75] {
        let mut sp = SnapPhase::default();
        let p0 = sp.step(SnapEvent::Paint {
            commit_gen: 1, drawn: 300.0, pinned: true, tail: Some((tail, 400.0)),
            tail_settled: true, virtual_before: 0.0, scale,
        });
        assert_eq!(p0, 0.0);
        let eff0 = (-300.0 * scale + p0).rem_euclid(1.0);
        // Synchronous reflow above shifts both tail and drawn by +21 pt.
        let p1 = sp.step(SnapEvent::Paint {
            commit_gen: 2, drawn: 321.0, pinned: true, tail: Some((tail, 421.0)),
            tail_settled: true, virtual_before: 0.0, scale,
        });
        let eff1 = (-321.0 * scale + p1).rem_euclid(1.0);
        assert!((eff1 - eff0).abs() < 1e-3, "scale {scale}: effective phase drifted {eff0} -> {eff1}");
        // Pure animation frame (Still) keeps phase constant and updates drawn.
        assert!(!sp.needs_sample(2, true, scale));
        assert_eq!(sp.step(SnapEvent::Still { drawn: 321.5 }), p1);
    }
}

#[test]
fn snap_phase_does_not_double_count_anchor_shift_followed_by_pin() {
    let tail = NodeId(9);
    let mut sp = SnapPhase::default();
    let _ = sp.step(SnapEvent::Paint {
        commit_gen: 1, drawn: 200.0, pinned: false, tail: Some((tail, 500.0)),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    let _ = sp.step(SnapEvent::AnchorShift(21.0));
    let p1 = sp.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 221.0, pinned: true, tail: Some((tail, 521.0)),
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
        commit_gen: 1, drawn: 300.0, pinned: true, tail: Some((tail, 500.0)),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    assert_eq!(p0, 0.0);
    // Virtual window slides by +149 pt (+186.25 px); drawn and tail.target[1] stay fixed.
    let p1 = sp.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 300.0, pinned: true, tail: Some((tail, 500.0)),
        tail_settled: true, virtual_before: 149.0, scale: 1.25,
    });
    let eff = ((149.0f32 - 300.0) * 1.25 + p1).rem_euclid(1.0);
    let base = (-300.0f32 * 1.25).rem_euclid(1.0);
    assert!((eff - base).abs() < 1e-3, "window slide drifted phase: {base} -> {eff}");
    // Unsettled growth commit does not leave stale tail Y for the next commit.
    let mut sp_u = SnapPhase::default();
    let _ = sp_u.step(SnapEvent::Paint {
        commit_gen: 1, drawn: 300.0, pinned: true, tail: Some((tail, 400.0)),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    let _ = sp_u.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 300.0, pinned: true, tail: Some((tail, 450.0)),
        tail_settled: false, virtual_before: 0.0, scale: 1.25,
    });
    assert!(sp_u.needs_sample(2, true, 1.25), "unsettled anchor must keep sampling until settled");
    // Animation settles on same commit_gen=2 at drawn=350, tail=450 (no absorption).
    let p_settle = sp_u.step(SnapEvent::Paint {
        commit_gen: 2, drawn: 350.0, pinned: true, tail: Some((tail, 450.0)),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    assert_eq!(p_settle, 0.0);
    // Next commit: viewport shrinks +20 pt with NO content reflow (tail stays 450, drawn=370).
    let p_after = sp_u.step(SnapEvent::Paint {
        commit_gen: 3, drawn: 370.0, pinned: true, tail: Some((tail, 450.0)),
        tail_settled: true, virtual_before: 0.0, scale: 1.25,
    });
    assert_eq!(p_after, 0.0, "must not falsely absorb after unsettled growth settled");

    // Scale change resets phase to 0.
    let p2 = sp.step(SnapEvent::Paint {
        commit_gen: 3, drawn: 300.0, pinned: true, tail: Some((tail, 500.0)),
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
            .child(el().key("resize").absolute(0.0, 0.0).size(10.0, 10.0).on_press_tx(|s: &mut St, tx| {
                tx.instant();
                s.pane_w = s.next_w;
            }))
    }

    for scale in [1.25f32, 1.5, 1.75] {
        let mut rt = Runtime::new(St { pane_w: 220.0, next_w: 220.0 }, view, (400.0, 260.0), Env::new(true, scale));
        rt.frame(0.0);
        let r0_top = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("r0")).unwrap().rect[1] * scale - 2.0;
        let row_glyph_ys = |rt: &Runtime<St>| -> Vec<f32> {
            rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH && i.rect[1] >= r0_top).map(|i| i.rect[1]).collect()
        };
        let row_rect_ys = |rt: &Runtime<St>| -> Vec<f32> {
            rt.instances.iter().filter(|i| i.params[1] == KIND_RECT && i.fill[3] > 0.0 && i.rect[1] >= r0_top).map(|i| i.rect[1]).collect()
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
            .child(el().key("resize").absolute(0.0, 0.0).size(10.0, 10.0).on_press_tx(|s: &mut St, tx| {
                tx.instant();
                s.pane_w = s.next_w;
            }))
    }

    for scale in [1.25f32, 1.5] {
        let mut rt = Runtime::new(St { pane_w: 220.0, next_w: 220.0 }, view, (400.0, 260.0), Env::new(true, scale));
        rt.frame(0.0);
        let r0_top = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("r0")).unwrap().rect[1] * scale - 2.0;
        let ys = |rt: &Runtime<St>| -> Vec<f32> {
            rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH && i.rect[1] >= r0_top).map(|i| i.rect[1]).collect()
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
            .child(el().key("resize").absolute(0.0, 0.0).size(10.0, 10.0).on_press_tx(|s: &mut St, tx| {
                tx.instant();
                s.pane_w = s.next_w;
            }))
    }

    for scale in [1.25f32, 1.5] {
        let mut rt = Runtime::new(St { pane_w: 220.0, next_w: 220.0 }, view, (400.0, 260.0), Env::new(true, scale));
        rt.frame(0.0);
        let want_top = (45.0 * scale + 0.5).floor();
        let header_top = |rt: &Runtime<St>| {
            rt.instances.iter().find(|i| i.params[1] == KIND_RECT && i.fill[3] > 0.0).unwrap().rect[1]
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
            .child(el().key("resize").absolute(0.0, 0.0).size(10.0, 10.0).on_press_tx(|s: &mut St, tx| {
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
            .child(el().key("reflow").absolute(0.0, 0.0).size(10.0, 10.0).on_press_tx(|s: &mut St, tx| {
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
            rt.instances.iter().filter(|i| i.params[1] == KIND_GLYPH).map(|i| i.rect[1]).collect()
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
