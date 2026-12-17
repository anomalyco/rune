#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::el::PassiveShapeMode;
use crate::render::Instance;
use crate::runtime::RuntimeCore;
use crate::window::Presented;
use crate::{
    Color, Cx, El, Env, Pixels, Runtime, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text,
    text_input,
};

const BAR_A: Color = Color { r: 0.2, g: 0.7, b: 0.4, a: 1.0 };
const BAR_B: Color = Color { r: 0.85, g: 0.35, b: 0.25, a: 1.0 };
const BG: Color = Color { r: 0.12, g: 0.14, b: 0.18, a: 1.0 };
const BORDER: Color = Color { r: 0.35, g: 0.4, b: 0.5, a: 1.0 };
const SIBLING: Color = Color { r: 0.18, g: 0.22, b: 0.3, a: 1.0 };
const CARET_COLOR: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const SEL_COLOR: Color = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.35 };

fn surface_config(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

/// Simulates the GPU renderer consuming pending glyph/image atlas uploads when a frame presents.
fn simulate_gpu_upload<S: 'static>(rt: &mut Runtime<S>) {
    let core = rt.core_mut();
    core.text.atlas.dirty = None;
    for p in &mut core.text.atlas.pages {
        p.dirty = None;
    }
    let _ = core.text.atlas.take_fills();
    for p in &mut core.images.pages {
        p.dirty = None;
    }
}

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&actual.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&expected.core().instances),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.core().instances.len(),
        expected.core().instances.len(),
    );
    assert_eq!(actual.core().marks, expected.core().marks, "{label}: marks differ");
    assert_eq!(actual.core().hit.hits, expected.core().hit.hits, "{label}: hits differ");
    assert_eq!(actual.core().paint.drawn, expected.core().paint.drawn, "{label}: drawn rects differ");
}

fn draw_bars(rev: u64, h: f32, mut sh: crate::Shape) -> crate::Shape {
    // 0 -> 1 bar, 1 -> 4 bars (grow), 2 -> 4 bars different color (same len),
    // 3 -> 1 bar (shrink), 4 -> 0 bars (non-empty -> empty), 5 -> 2 bars (empty -> non-empty).
    let count = match rev {
        0 | 3 => 1,
        1 | 2 => 4,
        4 => 0,
        _ => 2,
    };
    let color = if rev % 2 == 0 { BAR_A } else { BAR_B };
    for k in 0..count {
        let x = k as f32 * 14.0;
        sh = sh.rect([x, 2.0, 10.0, (h - 4.0).max(2.0)], color);
    }
    sh
}

#[test]
fn quiet_repaint_splices_dirty_versioned_shape_bit_identically_across_len_transitions() {
    struct St {
        tick: u32,
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let chart = crate::memo("chart", 0u8, move || {
            let rev_c = Rc::clone(&rev);
            el().key("chart")
                .size(100.0, 24.0)
                .fill(BG)
                .border(1.0, BORDER)
                .brightness(1.15)
                .shape_with_rev(rev, move |[_w, h], _, sh| draw_bars(rev_c.get(), h, sh))
        });
        col()
            .key("root")
            .size(200.0, 120.0)
            .clip_rounded(6.0)
            .child(el().key("before").size(30.0 + st.tick as f32, 20.0).fill(SIBLING))
            .child(chart)
            .child(el().key("after").size(60.0, 20.0).fill(SIBLING))
            .child(text("footer").key("footer"))
    }

    let rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        St { tick: 0, rev: Rc::clone(&rev) },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().track_marks = true;
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);

    for next_rev in 1..=5u64 {
        rev.set(next_rev);
        rt.update(|st, tx| {
            tx.instant();
            st.tick += 1;
        });
        let paint_before = rt.core().paint_count();
        RuntimeCore::with_passive_shape_mode_in(
            &mut rt,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(0.065),
        );
        let paint_after_hold = rt.core().paint_count();
        let build_gen_after_hold = rt.core().tree.build_gen;
        assert_eq!(paint_after_hold, paint_before + 1, "Hold step paints once");
        assert!(rt.core().has_dirty_versioned_shape());

        let repainted = rt.core_mut().repaint_dirty_versioned_shapes();
        assert!(repainted);
        assert!(
            rt.core().paint.fast.or_init().last_repaint_spliced,
            "rev={next_rev}: expected fast in-place splice without second full build"
        );
        assert_eq!(
            rt.core().tree.build_gen,
            build_gen_after_hold,
            "rev={next_rev}: splice must not execute a second full build()"
        );
        assert_eq!(
            rt.core().paint_count(),
            paint_after_hold + 1,
            "rev={next_rev}: splice must advance cycles.paint for web/renderer cache safety"
        );
        assert!(!rt.core().has_dirty_versioned_shape());

        // Single-frame PaintKeep accounting stays exact.
        let total = rt.core().tree.nodes.len() as u32;
        let (hits, misses) = rt.core().paint.keep_frame_counts();
        assert_eq!(hits + misses, total, "rev={next_rev}: single-frame keep count mismatch");

        // Compare byte-for-byte against a brand new Live runtime at the exact same state.
        let mut fresh = Runtime::new(
            St { tick: next_rev as u32, rev: Rc::new(Cell::new(next_rev)) },
            view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        fresh.core_mut().track_marks = true;
        fresh.frame(0.0);
        assert_bit_identical(&rt, &fresh, &format!("splice rev={next_rev}"));
    }

    // Subsequent debug-verified PaintKeep pass must report 0 mismatches against spliced records.
    rt.core_mut().set_paint_keep_force_copy(false);
    rt.frame(0.016);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
}

#[test]
fn quiet_repaint_fallback_preserves_paint_keep_reuse_instead_of_cold_repaint() {
    struct St {
        tick: u32,
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        // Non-leaf shape_with_rev (has a child) forces fallback to `self.build()`.
        let chart = el()
            .key("chart-parent")
            .size(100.0, 24.0)
            .shape_with_rev(Rc::clone(&rev), move |[_w, h], _, sh| {
                sh.rect([0.0, 0.0, 12.0 + rev.get() as f32 * 10.0, h], BAR_A)
            })
            .child(el().key("inner").size(8.0, 8.0).fill(BAR_B));

        let mut root = col()
            .key("root")
            .size(240.0, 200.0)
            .child(el().key("hdr").size(40.0 + st.tick as f32, 16.0).fill(SIBLING))
            .child(chart);
        // Unchanged static sibling subtrees that MUST be copied by PaintKeep on Live fallback.
        for k in 0..8 {
            root = root.child(
                row()
                    .key(format!("sib-{k}"))
                    .size(120.0, 16.0)
                    .child(el().key(format!("a-{k}")).size(20.0, 12.0).fill(BG))
                    .child(el().key(format!("b-{k}")).size(30.0, 12.0).fill(SIBLING)),
            );
        }
        root
    }

    let rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        St { tick: 0, rev: Rc::clone(&rev) },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);

    rev.set(1);
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.08),
    );

    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(
        !rt.core().paint.fast.or_init().last_repaint_spliced,
        "non-leaf versioned shape must exercise the fallback self.build() path"
    );
    let total = rt.core().tree.nodes.len() as u32;
    let (hits, misses) = rt.core().paint.keep_frame_counts();
    assert_eq!(hits + misses, total);
    // Regression check: before advancing `keep.frame`, `second == true` forced `hits == 0`.
    assert!(
        hits >= 24,
        "fallback Live repaint must reuse unchanged sibling subtrees via PaintKeep (hits={hits}, misses={misses}, total={total})"
    );
    assert!(!rt.core().has_dirty_versioned_shape());

    let mut fresh = Runtime::new(
        St { tick: 1, rev: Rc::new(Cell::new(1)) },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);
    assert_bit_identical(&rt, &fresh, "fallback Live repaint");
}

#[test]
fn quiet_repaint_splices_multiple_dirty_shapes_bit_identically() {
    struct St {
        tick: u32,
        rev_a: Rc<Cell<u64>>,
        rev_b: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let ra = Rc::clone(&st.rev_a);
        let rb = Rc::clone(&st.rev_b);
        let chart_a = crate::memo("chart-a", 0u8, move || {
            let r = Rc::clone(&ra);
            el().key("a").size(80.0, 20.0).shape_with_rev(ra, move |[_w, h], _, sh| {
                draw_bars(r.get(), h, sh)
            })
        });
        let chart_b = crate::memo("chart-b", 0u8, move || {
            let r = Rc::clone(&rb);
            el().key("b").size(80.0, 20.0).shape_with_rev(rb, move |[_w, h], _, sh| {
                draw_bars(r.get(), h, sh)
            })
        });
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(el().key("lead").size(10.0 + st.tick as f32, 10.0).fill(BG))
            .child(chart_a)
            .child(el().key("mid").size(40.0, 10.0).fill(SIBLING))
            .child(chart_b)
            .child(el().key("tail").size(50.0, 10.0).fill(BORDER))
    }

    let rev_a = Rc::new(Cell::new(0u64)); // 1 bar
    let rev_b = Rc::new(Cell::new(1u64)); // 4 bars
    let mut rt = Runtime::new(
        St { tick: 0, rev_a: Rc::clone(&rev_a), rev_b: Rc::clone(&rev_b) },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);

    // `a` grows (1 -> 4 bars), `b` shrinks (4 -> 1 bar) simultaneously.
    rev_a.set(1);
    rev_b.set(3);
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.07),
    );
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);

    let mut fresh = Runtime::new(
        St { tick: 1, rev_a: Rc::new(Cell::new(1)), rev_b: Rc::new(Cell::new(3)) },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);
    assert_bit_identical(&rt, &fresh, "multi-shape simultaneous grow/shrink splice");

    // Verify next frame PaintKeep self-check sees exact updated recs.
    rt.core_mut().set_paint_keep_force_copy(false);
    rt.frame(0.016);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
}

#[test]
fn quiet_timer_unchanged_frames_skip_build_even_with_scroll_input_and_dirty_versioned_shape() {
    struct St {
        edit: TextEdit,
        rev: Rc<Cell<u64>>,
        tick: u32,
        polls: Rc<Cell<u32>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let mut list = col().key("list").size(200.0, 120.0).scroll(ScrollSpec::default());
        for k in 0..6 {
            list = list.child(
                text(format!("row {k} (t={})", st.tick))
                    .key(format!("r-{k}")),
            );
        }
        col()
            .key("root")
            .size(220.0, 200.0)
            .child(list)
            .child(
                text_input(&st.edit, TextStyle::new(13.0, 400.0))
                    .key("composer")
                    .label("composer")
                    .size(200.0, 28.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .on_edit(|s: &mut St| &mut s.edit),
            )
            .child(crate::memo("spark", 0u8, move || {
                let r = Rc::clone(&rev);
                el().key("spark")
                    .size(100.0, 20.0)
                    .shape_with_rev(rev, move |[_w, h], _, sh| draw_bars(r.get(), h, sh))
            }))
    }

    let rev = Rc::new(Cell::new(0u64));
    let polls = Rc::new(Cell::new(0u32));
    let cfg = surface_config(220, 200);
    let mut rt = Runtime::new(
        St { edit: TextEdit::new("draft"), rev: Rc::clone(&rev), tick: 0, polls: Rc::clone(&polls) },
        view,
        (220.0, 200.0),
        Env::new(true, 1.0),
    );
    fn poll_noop(st: &mut St, _now: f64, tx: &mut Tx) -> bool {
        st.polls.set(st.polls.get() + 1);
        tx.wake_after(std::time::Duration::from_millis(75));
        false
    }
    rt.poll = Some(poll_noop);
    assert!(!rt.frame(0.0));
    simulate_gpu_upload(&mut rt);
    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);
    let paints_after_boot = rt.core().paint_count();
    let total_nodes = rt.core().tree.nodes.len() as u32;

    // Step 5 resting quiet timer wakes with dt > 50 ms while passive shape rev advances every wake.
    for step in 1..=5u64 {
        rev.set(step);
        let animating = RuntimeCore::with_passive_shape_mode_in(
            &mut rt,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(0.075),
        );
        assert!(!animating);
        assert!(presented.as_ref().unwrap().unchanged(&rt, &cfg, animating, None));
        assert_eq!(rt.core().paint_count(), paints_after_boot, "step={step}: build must be skipped");
        assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, step);
        let counts = rt.core().cache_counts();
        assert_eq!((counts.paint_hits, counts.paint_misses), (total_nodes, 0));
    }
    assert!(polls.get() >= 6, "poll timer must still run on every quiet wake (polls={})", polls.get());
    assert!(rt.core().has_dirty_versioned_shape(), "pending passive rev must stay pending");

    // Now a real timer tick updates state -> draws + splices -> next quiet wake skips immediately!
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    let animating = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.085),
    );
    assert!(!presented.as_ref().unwrap().unchanged(&rt, &cfg, animating, None));
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    simulate_gpu_upload(&mut rt);
    Presented::record(&mut presented, &rt, &cfg, false);
    let paints_after_draw = rt.core().paint_count();

    let skips_before_next = rt.core().paint.fast.or_init().idle_build_skips;
    rev.set(6);
    let animating = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.060),
    );
    assert!(presented.as_ref().unwrap().unchanged(&rt, &cfg, animating, None));
    assert_eq!(
        rt.core().paint_count(),
        paints_after_draw,
        "immediately following quiet frame after splice must skip build on the first wake"
    );
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_before_next + 1);
}

#[test]
fn quiet_idle_skip_still_repaints_on_caret_blink_and_in_place_pixels_and_env_change() {
    struct St {
        edit: TextEdit,
        px: Pixels,
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        col()
            .key("root")
            .size(220.0, 120.0)
            .child(
                text_input(&st.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .label("field")
                    .size(180.0, 32.0)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_blink(true)
                    .on_edit(|s: &mut St| &mut s.edit),
            )
            .child(el().key("img").size(16.0, 16.0).pixels(&st.px))
            .child(
                el().key("chart")
                    .size(80.0, 16.0)
                    .shape_with_rev(Rc::clone(&rev), move |[_w, h], _, sh| {
                        draw_bars(rev.get(), h, sh)
                    }),
            )
    }

    let px = Pixels::new();
    px.set(4, 4, [255, 0, 0, 255].repeat(16));
    let mut edit = TextEdit::new("hello");
    edit.focused = true;
    let rev = Rc::new(Cell::new(0u64));
    let cfg = surface_config(220, 120);
    let mut rt = Runtime::new(
        St { edit, px: px.clone(), rev: Rc::clone(&rev) },
        view,
        (220.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_system_caret_blink(Some((0.53, 0.53)));
    rt.window_focus(true);
    rt.set_live_visible(true);
    assert!(!rt.frame(0.0));
    simulate_gpu_upload(&mut rt);
    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);
    let base_paints = rt.core().paint_count();

    // Before 530 ms blink deadline: quiet wakes skip build!
    for dt in [0.08, 0.10, 0.12] {
        let anim = RuntimeCore::with_passive_shape_mode_in(
            &mut rt,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(dt),
        );
        assert!(presented.as_ref().unwrap().unchanged(&rt, &cfg, anim, None));
    }
    assert_eq!(rt.core().paint_count(), base_paints, "pre-blink quiet wakes must skip build");
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, 3);

    // Cross 530 ms deadline (0.30 + 0.25 = 0.55 s) with a dirty passive shape rev:
    // hard caret blink toggles in place without a full build -> !unchanged -> splice updates chart!
    rev.set(1);
    let anim = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.25),
    );
    assert_eq!(
        rt.core().paint_count(),
        base_paints,
        "due hard caret blink must patch in place without running full build"
    );
    assert_eq!(rt.core().paint.fast.or_init().quiet_loop_patches, 1);
    assert!(!presented.as_ref().unwrap().unchanged(&rt, &cfg, anim, None));
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    simulate_gpu_upload(&mut rt);
    Presented::record(&mut presented, &rt, &cfg, false);

    // While hidden, before next 530 ms blink (0.55 + 0.09 = 0.64 < 1.08): skips build again!
    let paints_hidden = rt.core().paint_count();
    let anim = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.09),
    );
    assert!(presented.as_ref().unwrap().unchanged(&rt, &cfg, anim, None));
    assert_eq!(rt.core().paint_count(), paints_hidden);

    // Same-size in-place `Pixels::set` refreshes the atlas slot without running full `build()`,
    // marks the page dirty so `Presented::unchanged` returns false, and updates pixel bytes in place.
    px.set(4, 4, [0, 255, 0, 255].repeat(16));
    let anim = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.02),
    );
    assert_eq!(
        rt.core().paint_count(),
        paints_hidden,
        "same-size in-place Pixels update must skip full build()"
    );
    assert!(
        !presented.as_ref().unwrap().unchanged(&rt, &cfg, anim, None),
        "in-place Pixels update must dirty image pages so the host draws"
    );
    simulate_gpu_upload(&mut rt);

    // Dimension-changing `Pixels::set` cannot reuse the slot -> must run full `build()`.
    px.set(8, 4, [0, 0, 255, 255].repeat(32));
    let _ = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.02),
    );
    assert_eq!(
        rt.core().paint_count(),
        paints_hidden + 1,
        "dimension-changing Pixels update must fall back to full build()"
    );

    // Changing scale/srgb_blend/focus must NOT skip build.
    let paints_px = rt.core().paint_count();
    rt.core_mut().paint.set_srgb_blend(false);
    let _ = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.02),
    );
    assert_eq!(rt.core().paint_count(), paints_px + 1, "srgb_blend change must repaint");

    // Invariant check.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn quiet_repaint_splice_shifts_subsequent_surface_and_shader_indices() {
    struct St {
        tick: u32,
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let chart = crate::memo("shader-chart", 0u8, move || {
            let r = Rc::clone(&rev);
            el().key("chart")
                .size(80.0, 20.0)
                .shape_with_rev(rev, move |[_w, h], _, sh| draw_bars(r.get(), h, sh))
        });
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(el().key("hdr").size(20.0 + st.tick as f32, 10.0).fill(BG))
            .child(chart)
            .child(el().key("after").size(40.0, 20.0).fill(SIBLING))
    }

    let rev = Rc::new(Cell::new(0u64)); // 1 bar
    let mut rt = Runtime::new(
        St { tick: 0, rev: Rc::clone(&rev) },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Grow chart 1 -> 4 bars (+3 instances) and verify a synthetic trailing `ElementShaderDraw`
    // and `SurfaceDraw` index shift by exactly +3, then shrink 4 -> 1 (-3) and shift back.
    rev.set(1);
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.05),
    );
    let tail_idx = (rt.core().instances.len() - 1) as u32;
    let fake_shader = crate::render::ElementShaderDraw::new(
        tail_idx,
        crate::ShaderSpec::new("@fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }"),
        [10.0, 10.0],
        [0.0, 0.0, 10.0, 10.0],
        1.0,
        0.0,
        [[0.0; 4]; 16],
        0,
    );
    rt.core_mut().paint.push_element_shader_for_test(fake_shader);
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    let shifted = rt.core().element_shaders()[0].layer_instance;
    assert_eq!(shifted, tail_idx + 3, "ElementShaderDraw::layer_instance must shift by +delta");

    // Shrink chart 4 -> 1 bars (-3 instances) and verify index shifts back cleanly.
    rev.set(3);
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    assert_eq!(
        rt.core().element_shaders()[0].layer_instance,
        tail_idx,
        "ElementShaderDraw::layer_instance must shift back by -delta"
    );
}
#[test]
fn quiet_repaint_inside_opacity_layer_falls_back_cleanly_across_empty_transitions() {
    struct St {
        tick: u32,
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let chart = crate::memo("opacity-chart", 0u8, move || {
            let r = Rc::clone(&rev);
            el().key("chart")
                .size(100.0, 24.0)
                .shape_with_rev(rev, move |[_w, h], _, sh| draw_bars(r.get(), h, sh))
        });
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(el().key("hdr").size(20.0 + st.tick as f32, 12.0).fill(BG))
            // `open_node_layers` resets `pinh.paint_opacity = 1.0` inside this isolated layer;
            // `in_open_layer` must track `!layers.is_empty()` so 0 <-> 1 and 0 <-> 4 transitions
            // fall back cleanly instead of skipping/corrupting layer folding.
            .child(col().key("fade-wrap").size(100.0, 24.0).opacity(0.5).child(chart))
    }

    // Start empty (rev 4 -> 0 bars), then 0 -> 1 (rev 0), 1 -> 0 (rev 4), 0 -> 4 (rev 1), 4 -> 0 (rev 4).
    let rev = Rc::new(Cell::new(4u64));
    let mut rt = Runtime::new(
        St { tick: 0, rev: Rc::clone(&rev) },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);

    for (step, next_rev) in [0u64, 4, 1, 4].into_iter().enumerate() {
        let tick = (step + 1) as u32;
        rev.set(next_rev);
        rt.update(|st, tx| {
            tx.instant();
            st.tick = tick;
        });
        RuntimeCore::with_passive_shape_mode_in(
            &mut rt,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(0.06),
        );
        assert!(rt.core_mut().repaint_dirty_versioned_shapes());
        assert!(
            !rt.core().paint.fast.or_init().last_repaint_spliced,
            "step={step} rev={next_rev}: empty/single transition inside opacity(0.5) must fall back"
        );
        assert!(!rt.core().has_dirty_versioned_shape());

        let mut fresh = Runtime::new(
            St { tick, rev: Rc::new(Cell::new(next_rev)) },
            view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        fresh.frame(0.0);
        assert_bit_identical(&rt, &fresh, &format!("opacity layer step={step} rev={next_rev}"));
    }

    rt.core_mut().set_paint_keep_force_copy(false);
    rt.frame(0.016);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
}

#[test]
fn quiet_idle_skip_invalidates_on_web_page_scroll() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("doc")
            .size(200.0, 1200.0)
            .child(el().key("top").size(200.0, 60.0).fill(BAR_A))
            .child(el().key("mid").size(200.0, 60.0).fill(BAR_B))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().page_mode();
    let _ = rt.core_mut().set_band(200.0, 200.0);
    assert!(!rt.frame(0.0));
    let y0 = rt.core().instances[0].rect[1];
    let paints0 = rt.core().paint_count();

    // Unchanged quiet frame in page mode skips build.
    let anim = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.06),
    );
    assert!(!anim);
    assert_eq!(rt.core().paint_count(), paints0, "unchanged page-mode quiet frame skips build");

    // `set_page_scroll` changes `host.page.top` / `root_y_offset()` without a commit: must repaint!
    assert!(rt.core_mut().set_page_scroll(30.0));
    let _ = RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.016),
    );
    assert_eq!(
        rt.core().paint_count(),
        paints0 + 1,
        "set_page_scroll must invalidate IdlePaintStamp and repaint"
    );
    assert!(
        (rt.core().instances[0].rect[1] - (y0 - 30.0)).abs() < 1e-3,
        "scrolled top instance must move by -30 px (y0={y0}, now={})",
        rt.core().instances[0].rect[1]
    );
}

#[test]
fn quiet_repaint_splice_preserves_non_srgb_theme_scope() {
    struct St {
        tick: u32,
        rev: Rc<Cell<u64>>,
        observed: Rc<Cell<Option<bool>>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        let observed = Rc::clone(&st.observed);
        let chart = crate::memo("blend-chart", 0u8, move || {
            let r = Rc::clone(&rev);
            let obs = Rc::clone(&observed);
            el().key("chart")
                .size(80.0, 20.0)
                .shape_with_rev(rev, move |[_w, h], _, sh| {
                    let srgb = crate::theme::blends_srgb();
                    obs.set(Some(srgb));
                    let c = crate::theme::for_blend(
                        Color { r: 0.2, g: 0.7, b: 0.4, a: 0.5 },
                        BG,
                    );
                    sh.rect([0.0, 0.0, 12.0 + r.get() as f32 * 8.0, h], c)
                })
        });
        col()
            .key("root")
            .size(160.0, 80.0)
            .child(el().key("hdr").size(16.0 + st.tick as f32, 10.0).fill(BG))
            .child(chart)
    }

    let rev = Rc::new(Cell::new(0u64));
    let observed = Rc::new(Cell::new(None));
    let mut rt = Runtime::new(
        St { tick: 0, rev: Rc::clone(&rev), observed: Rc::clone(&observed) },
        view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().paint.set_srgb_blend(false);
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);
    assert_eq!(observed.get(), Some(false));

    observed.set(None);
    rev.set(1);
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.05),
    );
    assert_eq!(observed.get(), None, "Hold must not invoke memoized shape builder");
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    assert_eq!(
        observed.get(),
        Some(false),
        "spliced Live resolve must execute inside theme::scope(false)"
    );

    let fresh_obs = Rc::new(Cell::new(None));
    let mut fresh = Runtime::new(
        St { tick: 1, rev: Rc::new(Cell::new(1)), observed: Rc::clone(&fresh_obs) },
        view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    fresh.core_mut().paint.set_srgb_blend(false);
    fresh.frame(0.0);
    assert_bit_identical(&rt, &fresh, "spliced srgb_blend(false)");
}

#[test]
fn quiet_repaint_fallback_preserves_drawn_rect_wrote_and_rotates_image_shown() {
    struct St {
        tick: u32,
        px: Pixels,
        rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rev = Rc::clone(&st.rev);
        // Non-leaf shape_with_rev forces the fallback `self.build()` path.
        let chart = el()
            .key("chart-parent")
            .size(80.0, 20.0)
            .shape_with_rev(Rc::clone(&rev), move |[_w, h], _, sh| {
                sh.rect([0.0, 0.0, 10.0 + rev.get() as f32 * 6.0, h], BAR_A)
            })
            .child(el().key("kid").size(6.0, 6.0).fill(BAR_B));
        col()
            .key("root")
            .size(160.0, 80.0)
            .child(el().key("hdr").size(16.0 + st.tick as f32, 10.0).fill(BG))
            .child(el().key("img").size(12.0, 12.0).pixels(&st.px))
            .child(chart)
    }

    let px = Pixels::new();
    px.set(4, 4, [20, 180, 90, 255].repeat(16));
    let rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        St { tick: 0, px: px.clone(), rev: Rc::clone(&rev) },
        view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rev.set(1);
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    RuntimeCore::with_passive_shape_mode_in(
        &mut rt,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(0.05),
    );
    // Simulate a Hold pass whose `write_drawn_rects()` latched a changed rect.
    rt.core_mut().paint.drawn_rect_wrote = true;
    // Evict `px`'s atlas slot so fallback `self.build()` must freshly place it (`touched = true`, `shown = false`).
    rt.core_mut().images.end_frame();
    rt.core_mut().images.rest();
    assert!(!rt.core().images.has_slot(&px, 0));

    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(!rt.core().paint.fast.or_init().last_repaint_spliced);
    assert!(
        rt.core().paint.drawn_rect_wrote,
        "fallback repaint must preserve drawn_rect_wrote instead of clearing it via begin_frame()"
    );
    assert!(rt.core().images.has_slot(&px, 0));
    // `images.end_frame()` must have rotated `px`'s newly placed slot from `touched` -> `shown`,
    // so an immediate `images.rest()` retains it instead of evicting it.
    rt.core_mut().images.rest();
    assert!(
        rt.core().images.has_slot(&px, 0),
        "fallback repaint must call images.end_frame() so newly placed slots stay shown across rest()"
    );
}