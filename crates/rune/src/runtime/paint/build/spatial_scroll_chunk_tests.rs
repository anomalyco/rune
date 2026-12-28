//! Regression tests for keeping spatial scroll chunks alive across virtual-list culling (#13062)
//! and foldable translucent wrapper layers (#13063).

#![forbid(unsafe_code)]

use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;

use crate::render::Kind;
use crate::runtime::paint::PaintSlotExt as _;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, el, row, text};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

#[cfg(feature = "cpu-boot")]
fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    use crate::render::cpu_boot::{self, Scene, Target};
    const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];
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

#[cfg(feature = "cpu-boot")]
fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

fn scroll_y<S: 'static>(rt: &mut Runtime<S>, key: &'static str, y: f64) {
    rt.update(|_, tx| {
        tx.live_only();
        tx.scroll_to_instant_f64(key, 0.0, y);
    });
    rt.frame_after_gap(1.0 / 60.0);
}

#[test]
fn virtual_rows_keeps_scroll_chunks_after_cull_without_growth_stacks() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col().w_full().virtual_rows(
            400,
            36.0,
            |_: &(), i| format!("r{i}").into(),
            |_: &(), i| {
                row()
                    .w_full()
                    .h(36.0)
                    .gap(8.0)
                    .child(text(format!("Item {i}")).font(TextStyle::new(14.0, 400.0)))
            },
        );
        col()
            .key("list")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), view, (320.0, 400.0), Env::new(true, 1.0));
        for _ in 0..10 {
            rt.frame_after_gap(1.0 / 60.0);
        }
        assert!(rt.core().motion.stacks.is_empty());
        assert!(!rt.core().motion.growth_active());
        assert!(!rt.draw_chunks().is_empty(), "initial virtual list should emit draw chunks");

        // Scroll until virtual culling retires at least one row.
        let mut culled_at = None;
        for y in (4..=2400).step_by(4) {
            scroll_y(&mut rt, "list", f64::from(y));
            if !rt.core().commit.virtual_culled.is_empty() {
                culled_at = Some(y);
                break;
            }
        }
        let cull_y = culled_at.expect("expected virtual_rows to cull rows while scrolling");
        assert!(rt.core().motion.stacks.is_empty());
        assert!(
            !rt.core().motion.growth_active(),
            "culling without growth stacks must not leave growth_active armed"
        );
        assert!(
            !rt.draw_chunks().is_empty(),
            "scroll chunks must stay active on the cull frame at y={cull_y}"
        );

        // Continue scrolling 1 pt/frame well past the cull: chunks stay active and almost every
        // frame hits the pure-scroll fast path instead of repainting.
        let paints_before = rt.paint_count();
        let mut chunked = 0usize;
        let steps = 200u32;
        for step in 1..=steps {
            scroll_y(&mut rt, "list", f64::from(cull_y + step));
            assert!(!rt.core().motion.growth_active());
            chunked += usize::from(!rt.draw_chunks().is_empty());
        }
        let paints = rt.paint_count() - paints_before;
        assert_eq!(chunked, steps as usize, "every post-cull frame should keep draw chunks");
        assert!(paints <= 4, "expected pure-scroll reuse after cull, got {paints} paints in {steps} frames");

        // Direct empty-stack invariant on `mark_growth_active` and `step_growth`.
        rt.core_mut().motion.mark_growth_active();
        assert!(!rt.core().motion.growth_active());
        assert!(!rt.core_mut().step_growth(1.0 / 60.0));
        assert!(!rt.core().motion.growth_active());
    });
}

#[test]
fn translucent_foldable_wrappers_keep_scroll_chunks_and_parity() {
    #[derive(Clone, Copy)]
    struct State {
        tick: u32,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let rows = col().w_full().virtual_rows(
            200,
            32.0,
            |_: &State, i| format!("r{i}").into(),
            |st: &State, i| {
                let badge = match i {
                    // Single-glyph translucent wrapper (folds to 1 primitive).
                    2 => row()
                        .size(24.0, 24.0)
                        .child(text("i").font(TextStyle::new(14.0, 400.0)))
                        .opacity(0.5),
                    // Pairwise-disjoint 2-rect translucent wrapper (folds to 2 primitives).
                    3 => row()
                        .size(40.0, 16.0)
                        .gap(8.0)
                        .opacity(0.5)
                        .child(el().size(12.0, 12.0).fill(rgb(0.9, 0.2, 0.2)))
                        .child(el().size(12.0, 12.0).fill(rgb(0.2, 0.8, 0.3))),
                    // Empty translucent wrapper (folds to 0 primitives).
                    4 => row().size(16.0, 16.0).opacity(0.5).child(el().size(8.0, 8.0)),
                    // Nested translucent wrappers around a single rect (both fold).
                    5 => row()
                        .size(16.0, 16.0)
                        .opacity(0.5)
                        .child(row().size(12.0, 12.0).opacity(0.5).child(el().size(10.0, 10.0).fill(rgb(0.3, 0.5, 0.95)))),
                    // Clipped parent around a single-rect translucent wrapper (integer-snapped).
                    6 => row()
                        .size(20.0, 20.0)
                        .clip_x()
                        .child(row().size(16.0, 16.0).opacity(0.5).child(el().size(14.0, 14.0).fill(rgb(0.9, 0.7, 0.2)))),
                    _ => el().size(12.0, 12.0).fill(rgb(0.4, 0.4, 0.5)),
                };
                let label = if i == 0 {
                    format!("Row 0 #{}", st.tick)
                } else {
                    format!("Row {i}")
                };
                row()
                    .w_full()
                    .h(32.0)
                    .gap(8.0)
                    .child(badge)
                    .child(text(label).font(TextStyle::new(13.0, 400.0)))
            },
        );
        col()
            .key("list")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    let size = (240.0, 280.0);
    let mut on = with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(State { tick: 0 }, view, size, Env::new(true, 1.0));
        rt.set_paint_keep_strict(true);
        for _ in 0..10 {
            rt.frame_after_gap(1.0 / 60.0);
        }
        rt
    });
    assert!(!on.draw_chunks().is_empty(), "foldable translucent wrappers must keep draw chunks");
    assert!(!on.has_layer_effects_in_chunks());
    assert!(
        on.instances.iter().all(|q| !matches!(q.kind(), Some(Kind::Layer | Kind::LayerEnd))),
        "folded wrappers must leave no Kind::Layer markers in the stream"
    );

    // Dirty an unrelated sibling row while `set_paint_keep_strict(true)` is active to verify
    // byte-exact `PaintKeep` reuse of the folded translucent rows inside the spatial scope.
    with_spatial_nodes_enabled(true, || {
        on.update(|st, tx| {
            st.tick += 1;
            tx.instant();
        });
        for _ in 0..4 {
            on.frame_after_gap(1.0 / 60.0);
        }
        assert!(!on.core().scene.store().running(), "sibling update should be settled");
        assert!(!on.draw_chunks().is_empty());

        // Scroll back and forth inside the populated window: zero repaints.
        let paints_before = on.paint_count();
        for step in 0..80_i32 {
            let y = (step % 40 - 20).abs() * 2;
            scroll_y(&mut on, "list", f64::from(y));
            assert!(!on.draw_chunks().is_empty(), "step {step}: draw chunks lost");
        }
        assert_eq!(on.paint_count() - paints_before, 0, "in-window scroll must not repaint");
    });

    #[cfg(feature = "cpu-boot")]
    {
        let mut off = with_spatial_nodes_enabled(false, || {
            let mut rt = Runtime::new(State { tick: 1 }, view, size, Env::new(true, 1.0));
            for _ in 0..10 {
                rt.frame_after_gap(1.0 / 60.0);
            }
            rt
        });
        for y in [0.0, 24.0, 60.0] {
            with_spatial_nodes_enabled(true, || scroll_y(&mut on, "list", y));
            with_spatial_nodes_enabled(false, || scroll_y(&mut off, "list", y));
            assert_eq!(
                max_channel_diff(&render_cpu(&off, 240, 280), &render_cpu(&on, 240, 280)),
                0,
                "pixel mismatch at scroll y={y}"
            );
        }
    }
}

#[test]
fn translucent_unfoldable_and_trailing_layers_spill_or_fold_cleanly() {
    // 1. Overlapping group opacity (fill + child) as the very last node in the tree: must spill
    //    and retry cleanly before `finish_paint_frame`, matching the flat stream byte-for-byte.
    fn trailing_overlap(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 80.0)
            .scroll(ScrollSpec::default())
            .child(el().size(100.0, 20.0).shrink_by(0.0).fill(rgb(0.2, 0.6, 0.3)))
            .child(
                row()
                    .size(60.0, 120.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.9, 0.2, 0.2))
                    .opacity(0.5)
                    .child(el().size(30.0, 30.0).fill(rgb(0.2, 0.2, 0.9))),
            )
    }
    let off = with_spatial_nodes_enabled(false, || {
        let mut rt = Runtime::new((), trailing_overlap, (120.0, 80.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    let mut on = with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), trailing_overlap, (120.0, 80.0), Env::new(true, 1.0));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    assert!(on.instances.iter().all(|q| q.spatial_id() == 0), "overlapping trailing layer must spill");
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&off.instances),
        bytemuck::cast_slice::<_, u8>(&on.instances),
        "spilled trailing overlap must match flat instances byte-for-byte"
    );

    // Exercise `close_one_layer` (when `PaintKeep` recording is bypassed via `off_once`).
    with_spatial_nodes_enabled(true, || {
        on.core_mut().paint.spatial.spilled_nodes.clear();
        on.core_mut().paint.keep.or_insert().off_once = true;
        on.core_mut().paint.repaint_pending = true;
        on.frame(1.0 / 60.0);
    });
    assert!(on.instances.iter().all(|q| q.spatial_id() == 0));
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&off.instances),
        bytemuck::cast_slice::<_, u8>(&on.instances),
    );

    // 2. More than 8 disjoint primitives inside a translucent wrapper: exceeds `end_layer`'s fold
    //    cap and spills cleanly to `sid = 0`.
    fn nine_disjoint(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 80.0)
            .scroll(ScrollSpec::default())
            .child(
                row()
                    .size(200.0, 20.0)
                    .shrink_by(0.0)
                    .gap(6.0)
                    .opacity(0.5)
                    .children((0..9).map(|_| el().size(8.0, 8.0).fill(rgb(0.8, 0.3, 0.2)))),
            )
            .child(el().size(200.0, 120.0).shrink_by(0.0).fill(rgb(0.2, 0.4, 0.6)))
    }
    let off9 = with_spatial_nodes_enabled(false, || {
        let mut rt = Runtime::new((), nine_disjoint, (200.0, 80.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    let on9 = with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), nine_disjoint, (200.0, 80.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    assert!(on9.instances.iter().all(|q| q.spatial_id() == 0));
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&off9.instances),
        bytemuck::cast_slice::<_, u8>(&on9.instances),
    );

    // 3. Foldable translucent wrapper as the very last node in the tree: keeps scroll chunks.
    fn trailing_foldable(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 80.0)
            .scroll(ScrollSpec::default())
            .child(el().size(100.0, 100.0).shrink_by(0.0).fill(rgb(0.2, 0.6, 0.3)))
            .child(
                row()
                    .size(40.0, 40.0)
                    .shrink_by(0.0)
                    .opacity(0.5)
                    .child(el().size(20.0, 20.0).fill(rgb(0.9, 0.2, 0.2))),
            )
    }
    let on_fold = with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), trailing_foldable, (120.0, 80.0), Env::new(true, 1.0));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    assert!(!on_fold.draw_chunks().is_empty(), "trailing foldable wrapper must keep draw chunks");
    assert!(on_fold.instances.iter().all(|q| !matches!(q.kind(), Some(Kind::Layer | Kind::LayerEnd))));
}
