//! Regression tests verifying lazy upload-prefix certification, `O(1)` skip on small/non-kept
//! frames, parent-memoized `exported_inh_exact_eq` on wide sibling trees, and bit-exact parity.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::render::upload::{BLOCK, same};
use crate::{Color, Cx, El, Env, LiveText, Runtime, TextStyle, col, el, row, text};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn flat_rows(count: usize, tail: &LiveText, tail_inside_list: bool) -> El {
    let font = TextStyle::new(11.0, 400.0);
    let mut list = col().key("list").w_full().gap(1.0);
    for idx in 0..count {
        list = list.child(
            row()
                .key(format!("r-{idx}"))
                .w_full()
                .h(4.0)
                .fill(rgb(0.14, 0.16, 0.22))
                .child(
                    el().key(format!("dot-{idx}"))
                        .size(3.0, 3.0)
                        .fill(rgb(0.3, 0.7, 0.9)),
                ),
        );
    }
    let tail_el = text("seed")
        .key("tail")
        .size(160.0, 16.0)
        .font(font)
        .color(Color::WHITE)
        .live_text(tail);
    let root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(rgb(0.06, 0.07, 0.10));
    if tail_inside_list {
        root.child(list.child(tail_el))
    } else {
        root.child(list).child(tail_el)
    }
}

#[test]
fn lazy_certification_skips_headless_frames_and_caches_repeated_queries() {
    struct Scene {
        tail: LiveText,
    }
    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        flat_rows(64, &s.tail, false)
    }

    let dt = 1.0 / 60.0;
    let mut rt = Runtime::new(
        Scene {
            tail: LiveText::new("v0"),
        },
        view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);

    rt.frame(0.0);
    for step in 1..=5 {
        rt.state.tail.set(format!("v{step}"));
        rt.frame(dt);
    }
    assert_eq!(
        rt.core().paint.fast.or_init().upload_prefix.cert_scans.get(),
        0,
        "headless Runtime::frame() without upload_prefix_proof() must perform zero certification walks"
    );

    let prev = rt.core().paint.keep.or_init().instances.clone();
    let p1 = rt.upload_prefix_proof().expect("first lazy proof");
    assert_eq!(rt.core().paint.fast.or_init().upload_prefix.cert_scans.get(), 1);
    assert!(p1.prefix_len >= 2 * BLOCK, "got {}", p1.prefix_len);
    assert!(same(&rt.instances[..p1.prefix_len], &prev[..p1.prefix_len]));

    // Repeated query on the same build (e.g. `next_instances_with_prefix` + `damage_skip_prefix`)
    // must hit the cached proof without re-walking the tree.
    let p2 = rt.upload_prefix_proof().expect("cached proof");
    assert_eq!(p1, p2);
    assert_eq!(rt.core().paint.fast.or_init().upload_prefix.cert_scans.get(), 1);
}

#[test]
fn small_and_non_kept_frames_bypass_prefix_certification_scan() {
    struct SmallScene {
        rows: usize,
        tail: LiveText,
    }
    fn view(s: &SmallScene, _: &mut Cx<SmallScene>) -> El {
        flat_rows(s.rows, &s.tail, true)
    }

    let dt = 1.0 / 60.0;
    // 1. Small panel (< MIN_UPLOAD_PREFIX_INSTANCES = 64 instances): zero scans even when queried.
    let mut small = Runtime::new(
        SmallScene {
            rows: 10,
            tail: LiveText::new("s0"),
        },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    small.set_paint_keep_strict(true);
    small.set_paint_keep_copies(true);
    small.frame(0.0);
    assert!(small.instances.len() < super::super::MIN_UPLOAD_PREFIX_INSTANCES);
    let p0 = small.upload_prefix_proof().expect("small seed proof");
    assert_eq!((p0.prefix_len, p0.suffix_len), (0, 0));
    assert_eq!(small.core().paint.fast.or_init().upload_prefix.cert_scans.get(), 0);

    small.state.tail.set("s1");
    small.frame(dt);
    let p1 = small.upload_prefix_proof().expect("small steady proof");
    assert_ne!(p1.next_stream_gen, 0);
    assert_ne!(p1.next_stream_gen, p0.next_stream_gen);
    assert_eq!((p1.prefix_len, p1.suffix_len), (0, 0));
    assert_eq!(
        small.core().paint.fast.or_init().upload_prefix.cert_scans.get(),
        0,
        "frames below MIN_UPLOAD_PREFIX_INSTANCES must not run tree certification"
    );

    // 2. Large scene with `unshifted_kept == 0` (e.g. zoom/scale change): zero scans when queried.
    let mut large = Runtime::new(
        SmallScene {
            rows: 64,
            tail: LiveText::new("l0"),
        },
        view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    large.set_paint_keep_strict(true);
    large.set_paint_keep_copies(true);
    large.frame(0.0);
    let seed_gen = large
        .upload_prefix_proof()
        .expect("large seed")
        .next_stream_gen;
    assert_ne!(seed_gen, 0);
    large.set_viewport((320.0, 480.0), 2.0);
    large.frame(dt);
    assert_eq!(large.core().paint.keep.or_init().unshifted_kept, 0);
    let p_zoom = large.upload_prefix_proof().expect("scale change proof");
    assert_eq!((p_zoom.prefix_len, p_zoom.suffix_len), (0, 0));
    assert_eq!(
        large.core().paint.fast.or_init().upload_prefix.cert_scans.get(),
        0,
        "non-kept rebuilds must short-circuit before walking the tree"
    );
}

#[test]
fn wide_sibling_tree_memoizes_parent_inh_check_to_tree_depth() {
    struct WideScene {
        tail: LiveText,
    }
    fn view(s: &WideScene, _: &mut Cx<WideScene>) -> El {
        // 256 clean siblings + 1 dirty tail inside the same open parent container `list`.
        flat_rows(256, &s.tail, true)
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        let mut rt = Runtime::new(
            WideScene {
                tail: LiveText::new("w0"),
            },
            view,
            (320.0, 1600.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.frame(0.0);
        rt.state.tail.set("w1");
        rt.frame(dt);

        let prev = rt.core().paint.keep.or_init().instances.clone();
        let before_inh = rt.core().paint.fast.or_init().upload_prefix.inh_eq_calls.get();
        let proof = rt.upload_prefix_proof().expect("wide sibling proof");
        let inh_calls = rt.core().paint.fast.or_init().upload_prefix.inh_eq_calls.get() - before_inh;

        assert!(proof.prefix_len >= 8 * BLOCK, "got {}", proof.prefix_len);
        assert!(same(&rt.instances[..proof.prefix_len], &prev[..proof.prefix_len]));
        assert!(
            inh_calls <= 4,
            "copies_mode={copies_mode}: expected O(depth) exported_inh_exact_eq calls, got {inh_calls}"
        );
    }
}

#[test]
fn inh_cold_eq_sans_clip_spill_matches_inh_keys_and_handles_signed_zero_nan_and_spill() {
    use crate::color_matrix::ColorMatrix;
    use crate::el::ScreenScale;
    use crate::render::NO_CLIP;
    use crate::runtime::paint::inh::{Inh, InhCold, InhMod, inh_keys};

    let base_inh = Inh::default();
    let rich = InhCold {
        first_fade: 0.75,
        fade: [0.0, 4.0, 0.0, 8.0],
        fade_origin: [0.0, 10.0, 200.0, 300.0],
        paint_fade: [0.0, 4.0, 0.0, 8.0],
        paint_fade_origin: [0.0, 10.0, 200.0, 300.0],
        rounded: Some(([1.0, 2.0, 100.0, 120.0], [6.0; 4])),
        outer: Some([[0.0, 0.0, 100.0, 100.0], [0.0; 4], NO_CLIP]),
        anchor: [12.0, 24.0],
        anchor_to: [12.0, 24.0],
        blur: 1.5,
        brightness: 0.9,
        color_matrix: Some(ColorMatrix::invert(0.5)),
        smart_invert_exempt: true,
        cover: [2.0, -3.0],
        pressed: 0.25,
        press_to: Some(Color { r: 0.2, g: 0.4, b: 0.6, a: 0.8 }),
        group_rect: [0.0, 0.0, 120.0, 40.0],
        group_hidden: true,
        still: (1.25, [4.0, 5.0], [6.0, 7.0]),
        held: (1.5, [8.0, 9.0], [10.0, 11.0]),
        scale_target: 1.25,
        scale_lands_at_one: false,
        press_off_by: [0.5, -0.5],
        snap_steady: [1.0, 2.0],
        snap_contain: [3.0, 4.0],
        snap_offset: [1.0, 0.0],
        snap_phase: 0.25,
        snap_phase_err: 1e-6,
        snap_phase_exact: 0.250001,
        snap_shift_int: 12,
        scroll_dy_err: 2e-5,
        scroll_rigid_err: 2e-5,
        exact_anchor_y: 48.25,
        exact_anchor_to_y: 48.25,
        has_exact_anchor: true,
        in_scroll: true,
        rigid_corr: [0.0, 0.125],
        rigid_gliding: [false, true],
        snap_layer: 2,
        snap_parent: None,
        growth_bottom: Some(240.0),
        screen_units: ScreenScale::STROKES,
        clip_spill: None,
    };

    // 1. Identical non-default `InhCold` (including differing `clip_spill`) matches bit-for-bit
    //    and yields identical `inh_keys`.
    let mut with_spill = rich;
    with_spill.clip_spill = Some(([1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0]));
    assert!(rich.eq_sans_clip_spill(&with_spill));
    assert!(with_spill.eq_sans_clip_spill(&rich));
    assert_eq!(
        inh_keys(&base_inh, &InhMod::DEFAULT, &rich, false, (NO_CLIP, NO_CLIP)),
        inh_keys(&base_inh, &InhMod::DEFAULT, &with_spill, false, (NO_CLIP, NO_CLIP)),
    );

    // 2. `-0.0` vs `+0.0` must return `false` so `exported_inh_exact_eq` never disagrees with
    //    `inh_keys` (which hashes `f32::to_bits()`).
    let mut neg_zero_f32 = InhCold::DEFAULT;
    neg_zero_f32.blur = -0.0;
    assert!(!InhCold::DEFAULT.eq_sans_clip_spill(&neg_zero_f32));

    let mut neg_zero_f64 = InhCold::DEFAULT;
    neg_zero_f64.scroll_dy_err = -0.0;
    assert!(!InhCold::DEFAULT.eq_sans_clip_spill(&neg_zero_f64));

    // 3. `NaN` in either `f32` or `f64` fields must always return `false`.
    let mut nan_blur = rich;
    nan_blur.blur = f32::NAN;
    assert!(!nan_blur.eq_sans_clip_spill(&nan_blur));
    let mut nan_gb = rich;
    nan_gb.growth_bottom = Some(f32::NAN);
    assert!(!nan_gb.eq_sans_clip_spill(&nan_gb));
    let mut nan_err = rich;
    nan_err.scroll_dy_err = f64::NAN;
    assert!(!nan_err.eq_sans_clip_spill(&nan_err));

    // 4. Individual non-`clip_spill` mutations must all be detected.
    let mut diff_cm = rich;
    diff_cm.color_matrix = Some(ColorMatrix::invert(0.75));
    assert!(!rich.eq_sans_clip_spill(&diff_cm));

    let mut diff_press = rich;
    diff_press.press_to = Some(Color { r: 0.2, g: 0.4, b: 0.6, a: 0.9 });
    assert!(!rich.eq_sans_clip_spill(&diff_press));

    let mut diff_rounded = rich;
    diff_rounded.rounded = Some(([1.0, 2.0, 100.0, 120.0], [7.0; 4]));
    assert!(!rich.eq_sans_clip_spill(&diff_rounded));

    let mut diff_screen = rich;
    diff_screen.screen_units = ScreenScale::NONE;
    assert!(!rich.eq_sans_clip_spill(&diff_screen));

    let mut diff_glide = rich;
    diff_glide.rigid_gliding = [false, false];
    assert!(!rich.eq_sans_clip_spill(&diff_glide));

    // 5. End-to-end certification through a scrolled container (non-default `InhCold` with
    //    `in_scroll: true` and clips) stays bit-exact without rehashing `inh_keys`.
    struct ScrollScene {
        tail: LiveText,
    }
    fn scroll_view(s: &ScrollScene, _: &mut Cx<ScrollScene>) -> El {
        col()
            .key("root")
            .size(320.0, 480.0)
            .fill(rgb(0.06, 0.07, 0.10))
            .child(
                col()
                    .key("viewport")
                    .size(320.0, 400.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(flat_rows(80, &s.tail, true)),
            )
    }
    let mut rt = Runtime::new(
        ScrollScene { tail: LiveText::new("s0") },
        scroll_view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    rt.state.tail.set("s1");
    rt.frame(1.0 / 60.0);
    let prev = rt.core().paint.keep.or_init().instances.clone();
    let proof = rt.upload_prefix_proof().expect("scrolled prefix proof");
    assert!(proof.prefix_len >= 2 * BLOCK, "got {}", proof.prefix_len);
    assert!(same(&rt.instances[..proof.prefix_len], &prev[..proof.prefix_len]));
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn dot_cycle_30hz_substeps_certify_prefix_and_interior_spans_skip_body_on_ticks_and_growth() {
    use crate::{Cycle, DotCycle, DotCycleDot};

    const STOPS: &[(f32, f32)] = &[
        (0.0, 1.0),
        (0.25, 0.7),
        (0.5, 0.2),
        (0.75, 0.5),
        (1.0, 1.0),
    ];
    fn spinner_dots() -> &'static [DotCycleDot] {
        static DOTS: std::sync::OnceLock<Vec<DotCycleDot>> = std::sync::OnceLock::new();
        DOTS.get_or_init(|| {
            (0..25usize)
                .map(|idx| DotCycleDot {
                    x: (idx % 5) as f32 * 3.0,
                    y: (idx / 5) as f32 * 3.0,
                    size: 2.0,
                    radius: 0.4,
                    still: 0.4,
                    cycle: Some(Cycle {
                        period: 1.8,
                        phase: idx as f32 / 25.0,
                        stops: STOPS,
                        still: 0.4,
                        fps: 30.0,
                    }),
                })
                .collect()
        })
    }

    struct AppScene {
        fps: f32,
        tail: LiveText,
    }
    fn app_view(s: &AppScene, _: &mut Cx<AppScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let mut prefix_tabs = row().key("prefix_tabs").h(18.0).gap(1.0);
        for i in 0..38usize {
            prefix_tabs = prefix_tabs.child(
                row()
                    .key(format!("t-{i}"))
                    .size(4.0, 14.0)
                    .fill(rgb(0.18, 0.20, 0.26))
                    .child(el().key(format!("tb-{i}")).size(2.0, 2.0).fill(rgb(0.4, 0.6, 0.8))),
            );
        }
        let spin_tab = el()
            .key("spin_tab")
            .size(16.0, 16.0)
            .pixel_snap(false)
            .dot_cycle(DotCycle {
                view: 16.0,
                color: Color::WHITE,
                fps: s.fps,
                dots: spinner_dots(),
                essential: false,
            });
        let tab_strip = row()
            .key("tab_strip")
            .w_full()
            .h(20.0)
            .child(prefix_tabs)
            .child(spin_tab);

        let mut body = col().key("body").w_full().gap(1.0);
        for i in 0..120usize {
            body = body.child(
                row()
                    .key(format!("b-{i}"))
                    .w_full()
                    .h(2.0)
                    .fill(rgb(0.12, 0.14, 0.18))
                    .child(el().key(format!("bi-{i}")).size(2.0, 2.0).fill(rgb(0.25, 0.55, 0.75))),
            );
        }

        let tail_box = col().key("tail_box").w_full().child(
            text("t0")
                .key("tail_txt")
                .size(300.0, 16.0)
                .font(font)
                .color(Color::WHITE)
                .live_text(&s.tail),
        );

        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(tab_strip)
            .child(body)
            .child(tail_box)
    }

    let mut rt = Runtime::new(
        AppScene {
            fps: 30.0,
            tail: LiveText::new("t0"),
        },
        app_view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);

    // 1. Sub-step frame at 165 Hz (same 30 Hz quantum): DotCycle stays clean so prefix covers
    //    both `tab_strip` (past the spinner) AND the entire 240-instance `body`!
    rt.state.tail.set("t1");
    rt.frame(1.0 / 165.0);
    let prev1 = rt.core().paint.keep.or_init().instances.clone();
    let p_substep = rt.upload_prefix_proof().expect("sub-step proof");
    assert!(
        p_substep.prefix_len >= 4 * BLOCK,
        "30 Hz sub-step must certify past DotCycle into body, got prefix_len={}",
        p_substep.prefix_len
    );
    assert!(same(
        &rt.instances[..p_substep.prefix_len],
        &prev1[..p_substep.prefix_len]
    ));

    // 2. Crossing a 30 Hz tick with a dirty tail (`new_len == base_len`): step directly to the
    //    armed 30 Hz `loop_wake` so `frame_split` runs one exact step where the spinner ticks and
    //    tail commits together (prefix stops before spinner, suffix is 0, interior span skips body).
    let dt_tick1 = rt
        .core()
        .motion
        .loop_wake()
        .map_or(1.0 / 30.0, |(due, _)| (due - rt.core().clock).max(0.0));
    rt.state.tail.set("t2");
    rt.frame(dt_tick1);
    let prev2 = rt.core().paint.keep.or_init().instances.clone();
    let p_tick = rt.upload_prefix_proof().expect("tick interior span proof");
    assert!(
        p_tick.prefix_len < 120,
        "ticking spinner must bound prefix_len, got {}",
        p_tick.prefix_len
    );
    assert_eq!(p_tick.suffix_len, 0);
    assert!(
        p_tick.span_count >= 1,
        "ticking spinner + dirty tail must emit interior clean span"
    );
    assert!(
        p_tick.total_clean_instances() >= 4 * BLOCK,
        "prefix + interior spans must skip body, got {}",
        p_tick.total_clean_instances()
    );
    for &sp in p_tick.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev2[sp.start as usize..sp.end as usize]
        ));
    }

    // 3. Crossing another 30 Hz tick while tail GROWS (`new_len != base_len`): suffix must stay 0,
    //    yet interior clean span STILL skips the unchanged `body`!
    let dt_tick2 = rt
        .core()
        .motion
        .loop_wake()
        .map_or(1.0 / 30.0, |(due, _)| (due - rt.core().clock).max(0.0));
    rt.state
        .tail
        .set("t3 streaming delta adds many glyph instances");
    rt.frame(dt_tick2);
    let prev3 = rt.core().paint.keep.or_init().instances.clone();
    assert_ne!(rt.instances.len(), prev3.len());
    let p_grow = rt.upload_prefix_proof().expect("length-changed interior proof");
    assert_eq!(p_grow.suffix_len, 0);
    assert!(
        p_grow.span_count >= 1,
        "length-changing tail must still emit interior clean span"
    );
    assert!(p_grow.total_clean_instances() >= 4 * BLOCK);
    for &sp in p_grow.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev3[sp.start as usize..sp.end as usize]
        ));
    }
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // 4. `Cycle::DISPLAY_RATE` spinner never falsely certifies on 165 Hz sub-steps, while its
    //    interior clean span still skips the clean `body`.
    let mut disp = Runtime::new(
        AppScene {
            fps: Cycle::DISPLAY_RATE,
            tail: LiveText::new("d0"),
        },
        app_view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    disp.set_paint_keep_strict(true);
    disp.set_paint_keep_copies(true);
    disp.frame(0.0);
    disp.state.tail.set("d1");
    disp.frame(1.0 / 165.0);
    let prev_d = disp.core().paint.keep.or_init().instances.clone();
    let p_disp = disp.upload_prefix_proof().expect("DISPLAY_RATE interior proof");
    assert!(
        p_disp.prefix_len < 120,
        "DISPLAY_RATE spinner must stop prefix_len before spinner, got {}",
        p_disp.prefix_len
    );
    assert!(p_disp.span_count >= 1);
    assert!(p_disp.total_clean_instances() >= 4 * BLOCK);
    for &sp in p_disp.clean_spans() {
        assert!(same(
            &disp.instances[sp.start as usize..sp.end as usize],
            &prev_d[sp.start as usize..sp.end as usize]
        ));
    }
    assert_eq!(disp.paint_keep_mismatches(), 0);
}
#[test]
fn prefix_spine_descends_balanced_self_layer_and_rejects_non_pointwise_layer() {
    struct SpineLayerScene {
        tail: LiveText,
        rotated: bool,
    }

    fn view(s: &SpineLayerScene, _: &mut Cx<SpineLayerScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        // `scroll` keeps the panel container itself non-keepable (`static_ok == false`), while
        // `layer_opacity(0.92)` makes it a balanced in-place `SELF_LAYER` with 40 clean children.
        let mut panel = col()
            .key("panel")
            .size(300.0, 260.0)
            .fill(rgb(0.10, 0.12, 0.16))
            .scroll(crate::ScrollSpec::default())
            .layer_opacity(0.92);
        if s.rotated {
            panel = panel.rotate(0.25);
        }
        for i in 0..40usize {
            panel = panel.child(
                row()
                    .key(format!("p-{i}"))
                    .w_full()
                    .h(4.0)
                    .fill(rgb(0.16, 0.18, 0.25))
                    .child(el().key(format!("pd-{i}")).size(3.0, 3.0).fill(rgb(0.4, 0.7, 0.9))),
            );
        }
        let tail = text("seed")
            .key("tail")
            .size(160.0, 18.0)
            .font(font)
            .color(Color::WHITE)
            .live_text(&s.tail);
        col()
            .key("root")
            .size(320.0, 320.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(panel)
            .child(tail)
    }

    let mut rt = Runtime::new(
        SpineLayerScene {
            tail: LiveText::new("a1"),
            rotated: false,
        },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let prev = rt.instances.clone();
    rt.state.tail.set("a2");
    rt.frame(1.0 / 60.0);

    let proof = rt
        .upload_prefix_proof()
        .expect("balanced SELF_LAYER spine must emit UploadPrefixProof");
    assert!(
        proof.prefix_len >= 80,
        "prefix_len must descend through closed balanced SELF_LAYER panel (got {})",
        proof.prefix_len
    );
    assert!(proof.prefix_has_layers);
    assert!(same(&rt.instances[..proof.prefix_len], &prev[..proof.prefix_len]));
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Rotated (non-in-place) SELF_LAYER fails closed on spine descent.
    let mut rot = Runtime::new(
        SpineLayerScene {
            tail: LiveText::new("b1"),
            rotated: true,
        },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rot.set_paint_keep_strict(true);
    rot.set_paint_keep_copies(true);
    rot.frame(0.0);
    rot.state.tail.set("b2");
    rot.frame(1.0 / 60.0);
    let rot_proof = rot.upload_prefix_proof().expect("proof record present");
    assert!(
        rot_proof.prefix_len < 16,
        "rotated SELF_LAYER must fail closed on spine descent (got prefix_len={})",
        rot_proof.prefix_len
    );
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn retained_upload_prefix_certifies_suffix_and_interior_spans_past_early_spinner() {
    use crate::present::{RetainedLayerId, RetainedLayerSpec};

    const STOPS: &[(f32, f32)] = &[(0.0, 0.25), (0.5, 1.0), (1.0, 0.25)];

    struct RetainedPrefixScene {
        tail: LiveText,
    }

    fn block(prefix: &str, count: usize) -> El {
        let mut c = col().key(prefix).w_full();
        for i in 0..count {
            c = c.child(
                el().key(format!("{prefix}-{i}"))
                    .size(16.0, 2.0)
                    .fill(rgb(0.15 + (i % 4) as f32 * 0.05, 0.24, 0.44)),
            );
        }
        c
    }

    fn view(s: &RetainedPrefixScene, _: &mut Cx<RetainedPrefixScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let spinner = el()
            .key("early-spin")
            .size(10.0, 10.0)
            .fill(Color::WHITE)
            .a11y_hidden()
            .cycle(crate::Cycle {
                period: 1.0,
                phase: 0.0,
                stops: STOPS,
                still: 0.5,
                fps: crate::Cycle::DISPLAY_RATE,
            });
        let retained_body = col()
            .key("ret-layer")
            .size(200.0, 170.0)
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9201)))
            .child(block("ret-item", 80));
        let tail = text("v0")
            .key("tail")
            .size(160.0, 16.0)
            .font(font)
            .color(Color::WHITE)
            .live_text(&s.tail);
        col()
            .key("root")
            .size(320.0, 420.0)
            .fill(rgb(0.06, 0.07, 0.10))
            .child(spinner)
            .child(block("lead-clean", 40))
            .child(retained_body)
            .child(block("trail-clean", 40))
            .child(tail)
    }

    let mut rt = Runtime::new(
        RetainedPrefixScene {
            tail: LiveText::new("v0"),
        },
        view,
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    assert!(rt.core().has_active_retained_layers());
    let prev1 = rt.instances.clone();

    // 1. Same-length full build with early spinner ticking: force full build (clearing idle_stamp)
    //    so `compute_retained_certified_upload_prefix` actually executes and certifies retained
    //    layer + trailing suffix + leading interior block (no 0% collapse).
    let build0 = rt.core().tree.build_gen;
    let scans0 = rt.core().paint.fast.or_init().upload_prefix.cert_scans.get();
    if let Some(fast) = rt.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    rt.frame(1.0 / 60.0);
    assert!(
        rt.core().tree.build_gen > build0,
        "test must run full build() rather than quiet loop skip"
    );
    let p1 = rt
        .upload_prefix_proof()
        .expect("retained frame past early spinner must emit UploadPrefixProof");
    assert!(
        rt.core().paint.fast.or_init().upload_prefix.cert_scans.get() > scans0,
        "retained UploadPrefix certification must execute on full build"
    );
    assert_ne!(p1.base_stream_gen, 0, "must not collapse to base=(0,0,0)");
    assert!(p1.prefix_len < 16, "early spinner stops prefix_len (got {})", p1.prefix_len);
    assert!(
        p1.suffix_len >= 120,
        "retained layer (80) + trailing block (40) must certify as suffix_len (got {})",
        p1.suffix_len
    );
    assert!(
        p1.span_count >= 1,
        "clean 40-instance block between spinner and z_slot must certify as interior clean_span"
    );
    assert!(p1.total_clean_instances() >= 160);
    let suf1 = rt.instances.len() - p1.suffix_len;
    assert!(same(&rt.instances[suf1..], &prev1[suf1..]));
    for &sp in p1.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev1[sp.start as usize..sp.end as usize]
        ));
    }

    // 2. Changed-length frame (tail text grows): suffix_len must stay 0 while interior clean_spans
    //    still certifies both the 40-instance base block and the 80-instance unchanged retained layer.
    let prev2 = rt.instances.clone();
    rt.state.tail.set("v2-longer-streaming-tail");
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.instances.len(), prev2.len());
    let p2 = rt
        .upload_prefix_proof()
        .expect("changed-length retained frame must emit UploadPrefixProof");
    assert_ne!(p2.base_stream_gen, 0);
    assert_eq!(p2.suffix_len, 0);
    assert!(
        p2.span_count >= 2,
        "expected clean_spans for base block + retained layer, got {}",
        p2.span_count
    );
    assert!(p2.total_clean_instances() >= 120);
    for &sp in p2.clean_spans() {
        assert!(same(
            &rt.instances[sp.start as usize..sp.end as usize],
            &prev2[sp.start as usize..sp.end as usize]
        ));
    }
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn retained_post_slot_interior_spans_small_prefix_and_invalidate_idle_gate() {
    use crate::present::{RetainedLayerId, RetainedLayerSpec};

    const STOPS: &[(f32, f32)] = &[(0.0, 0.25), (0.5, 1.0), (1.0, 0.25)];
    struct PostRetainedScene { tail: LiveText, dirty_sub: LiveText }
    fn sub_block(prefix: &str, count: usize) -> El {
        let mut c = col().key(prefix).w_full();
        for i in 0..count {
            c = c.child(el().key(format!("{prefix}-{i}")).size(16.0, 2.0).fill(rgb(0.18 + (i % 4) as f32 * 0.05, 0.28, 0.46)));
        }
        c
    }
    fn view(s: &PostRetainedScene, _: &mut Cx<PostRetainedScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let spinner = el().key("early-spin").size(10.0, 10.0).fill(Color::WHITE).a11y_hidden().cycle(crate::Cycle {
            period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: crate::Cycle::DISPLAY_RATE,
        });
        let retained_body = col().key("ret-layer").size(200.0, 160.0)
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9209)))
            .child(sub_block("ret-item", 72));
        // 1-quad `.fill()` background + two sub-32 clean blocks (20 + 20) + dirty sibling:
        // pre-child box comparison keeps background + 40 children merged into a >= 40 span.
        let post_panel = col().key("post-panel").w_full().fill(rgb(0.10, 0.12, 0.16))
            .child(sub_block("post-a", 20))
            .child(sub_block("post-b", 20))
            .child(text("s0").key("dirty-sub").size(80.0, 12.0).font(font).color(Color::WHITE).live_text(&s.dirty_sub));
        let tail = text("t0").key("tail").size(140.0, 14.0).font(font).color(Color::WHITE).live_text(&s.tail);
        col().key("root").size(320.0, 460.0).fill(rgb(0.06, 0.07, 0.10))
            .child(spinner).child(retained_body).child(post_panel).child(tail)
    }

    let mut rt = Runtime::new(
        PostRetainedScene { tail: LiveText::new("t0"), dirty_sub: LiveText::new("s0") },
        view, (320.0, 460.0), Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    assert!(rt.core().has_active_retained_layers());
    let ret_end = {
        let b = rt.core().paint.present.as_deref().expect("present bridge");
        b.shifts.entries[0].z_slot + b.shifts.entries[0].inserted
    };

    // 1. Mutate `dirty_sub` and grow `tail` (`suffix_len == 0`) while `early-spin` stops `prefix_len < 64`:
    //    post-retained `[ret_end..suffix_start)` must certify the merged post-panel clean span.
    let prev = rt.instances.clone();
    rt.state.dirty_sub.set("s1");
    rt.state.tail.set("t1-longer-hud-status");
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.instances.len(), prev.len());
    let p = rt.upload_prefix_proof().expect("post-retained clean span must emit UploadPrefixProof");
    assert_ne!(p.base_stream_gen, 0);
    assert!(p.prefix_len < super::super::MIN_UPLOAD_PREFIX_INSTANCES);
    assert_eq!(p.suffix_len, 0);
    assert!(
        p.clean_spans().iter().any(|sp| sp.start as usize >= ret_end && sp.len() >= 40),
        "expected post-retained clean span >= 40 starting >= ret_end ({ret_end}), got {:?}",
        p.clean_spans()
    );
    for &sp in p.clean_spans() {
        assert!(same(&rt.instances[sp.start as usize..sp.end as usize], &prev[sp.start as usize..sp.end as usize]));
    }

    // 2. `invalidate_idle()` preserves `upload_prefix` while CPU matches GPU `uploaded_stream_gen`,
    //    and invalidates fail-closed once CPU diverges.
    let (paint_id, submitted_len) = (rt.core().paint_count(), rt.instances.len());
    rt.core_mut().note_upload_prefix_submitted(paint_id, Some(p), submitted_len);
    let gen_before = rt.core().paint.fast.or_init().upload_prefix.active_stream_gen;
    assert_ne!(gen_before, 0);
    if let Some(fast) = rt.core_mut().paint.fast.get_mut() { fast.invalidate_idle(); }
    assert_eq!(rt.core().paint.fast.or_init().upload_prefix.active_stream_gen, gen_before);
    rt.state.tail.set("t2-unsubmitted");
    rt.frame(1.0 / 60.0);
    assert_ne!(
        rt.core().paint.fast.or_init().upload_prefix.active_stream_gen,
        rt.core().paint.fast.or_init().upload_prefix.uploaded_stream_gen
    );
    if let Some(fast) = rt.core_mut().paint.fast.get_mut() { fast.invalidate_idle(); }
    assert_eq!(rt.core().paint.fast.or_init().upload_prefix.active_stream_gen, 0);
}

#[test]
fn small_prefix_and_small_suffix_certify_alongside_interior_clean_spans() {
    struct SplitScene { early: LiveText, mid_dirty: LiveText }
    fn view(s: &SplitScene, _: &mut Cx<SplitScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        col().key("root").size(240.0, 420.0).fill(rgb(0.05, 0.06, 0.09))
            .child(solid_block("lead", 10))
            .child(text("aa").key("early").size(40.0, 12.0).font(font).color(Color::WHITE).live_text(&s.early))
            .child(solid_block("mid-clean", 72))
            .child(text("bb").key("mid-dirty").size(40.0, 12.0).font(font).color(Color::WHITE).live_text(&s.mid_dirty))
            .child(solid_block("tail-small", 12))
    }

    let mut rt = Runtime::new(
        SplitScene { early: LiveText::new("aa"), mid_dirty: LiveText::new("bb") },
        view, (240.0, 420.0), Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let prev = rt.instances.clone();
    rt.state.early.set("cc");
    rt.state.mid_dirty.set("dd");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.instances.len(), prev.len());

    let p = rt.upload_prefix_proof().expect("small prefix + small suffix + interior span >= 64 must certify");
    assert_ne!(p.base_stream_gen, 0);
    assert!(p.prefix_len > 0 && p.prefix_len < super::super::MIN_UPLOAD_PREFIX_INSTANCES);
    assert!(p.suffix_len >= 12 && p.suffix_len < super::super::MIN_UPLOAD_PREFIX_INSTANCES);
    assert!(p.prefix_len + p.suffix_len < super::super::MIN_UPLOAD_PREFIX_INSTANCES);
    assert!(p.span_count >= 1 && p.total_clean_instances() >= super::super::MIN_UPLOAD_PREFIX_INSTANCES);
    assert!(same(&rt.instances[..p.prefix_len], &prev[..p.prefix_len]));
    let suf = rt.instances.len() - p.suffix_len;
    assert!(same(&rt.instances[suf..], &prev[suf..]));
    for &sp in p.clean_spans() {
        assert!(same(&rt.instances[sp.start as usize..sp.end as usize], &prev[sp.start as usize..sp.end as usize]));
    }
}

fn solid_block(prefix: &str, count: usize) -> El {
    (0..count).fold(col().key(prefix).w_full(), |c, i| {
        c.child(el().key(format!("{prefix}-{i}")).size(12.0, 2.0).fill(rgb(0.2 + (i % 3) as f32 * 0.1, 0.3, 0.5)))
    })
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn multi_retained_mutating_certifies_suffix_and_mid_span_and_shift_fails_closed() {
    use crate::present::{RetainedLayerId, RetainedLayerSpec};
    struct S { flip: bool, extra: usize }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let dot = el().key("ra-dot").size(8.0, 8.0).fill(if s.flip { rgb(0.9, 0.2, 0.2) } else { rgb(0.2, 0.9, 0.2) });
        let ra = col().key("ra").size(200.0, 100.0).retained_layer(RetainedLayerSpec::new(RetainedLayerId(9211))).child(dot).child(solid_block("ra-i", 20 + s.extra));
        let rb = col().key("rb").size(200.0, 100.0).retained_layer(RetainedLayerSpec::new(RetainedLayerId(9212))).child(solid_block("rb-i", 20));
        col().key("root").size(320.0, 640.0).fill(rgb(0.06, 0.07, 0.10)).child(solid_block("lead", 64)).child(ra).child(solid_block("mid", 40)).child(rb).child(solid_block("trail", 40))
    }
    let mut rt = Runtime::new(S { flip: false, extra: 0 }, view, (320.0, 640.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true); rt.set_paint_keep_copies(true); rt.frame(0.0);
    let (ra_s, ra_e, rb_s) = {
        let b = rt.core().paint.present.as_deref().expect("present bridge");
        assert_eq!((b.contents.len(), b.shifts.entries.len()), (2, 2));
        let (e0, e1) = (b.shifts.entries[0], b.shifts.entries[1]);
        (e0.z_slot, e0.z_slot + e0.inserted, e1.z_slot + e0.inserted)
    };
    // 1. Mutate retained layer 1 in place (same length): mid span and trailing suffix both certify.
    let prev1 = rt.instances.clone();
    rt.update(|s, tx| { s.flip = true; tx.instant(); }); rt.frame(1.0 / 60.0);
    assert_eq!(rt.instances.len(), prev1.len());
    let p1 = rt.upload_prefix_proof().expect("multi-retained same-len proof");
    assert!(p1.base_stream_gen != 0 && p1.prefix_len <= ra_s && p1.suffix_len >= 40, "p1={p1:?}");
    assert!(p1.clean_spans().iter().any(|sp| sp.start as usize >= ra_e && (sp.end as usize) <= rb_s && sp.len() >= 40), "spans={:?}", p1.clean_spans());
    let suf1 = rt.instances.len() - p1.suffix_len;
    assert!(same(&rt.instances[..p1.prefix_len], &prev1[..p1.prefix_len]) && same(&rt.instances[suf1..], &prev1[suf1..]));
    assert!(p1.clean_spans().iter().all(|sp| ((sp.end as usize) <= ra_s || (sp.start as usize) >= ra_e) && same(&rt.instances[sp.start as usize..sp.end as usize], &prev1[sp.start as usize..sp.end as usize])));
    // 2. Grow retained layer 1 (total_len != prev_len): suffix and shifted spans fail closed.
    let prev2 = rt.instances.clone();
    rt.update(|s, tx| { s.extra = 4; tx.instant(); }); rt.frame(1.0 / 60.0);
    assert_ne!(rt.instances.len(), prev2.len());
    let p2 = rt.upload_prefix_proof().expect("multi-retained shifted proof");
    assert!(p2.base_stream_gen != 0 && p2.prefix_len >= 64 && p2.prefix_len <= ra_s && p2.suffix_len == 0 && p2.clean_spans().iter().all(|sp| (sp.end as usize) <= ra_s), "p2={p2:?}");
    assert!(same(&rt.instances[..p2.prefix_len], &prev2[..p2.prefix_len]));
}

#[test]
fn lifted_tail_certifies_unchanged_suffix_and_fails_closed_on_change() {
    struct S { early: bool, raised: bool, middle: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let early = el().key("early").size(10.0, 10.0).fill(if s.early { rgb(0.9, 0.2, 0.2) } else { rgb(0.2, 0.2, 0.9) });
        let badge = el().key("badge").raise().size(20.0, 12.0).fill(if s.raised { rgb(0.1, 0.8, 0.4) } else { rgb(0.8, 0.4, 0.1) });
        let root = col().key("root").size(320.0, 480.0).fill(rgb(0.06, 0.07, 0.10)).child(early);
        if s.middle { root.child(badge).child(solid_block("body", 72)) } else { root.child(solid_block("body", 72)).child(badge) }
    }
    for middle in [false, true] {
        let mut rt = Runtime::new(S { early: false, raised: false, middle }, view, (320.0, 480.0), Env::new(true, 1.0));
        rt.set_paint_keep_strict(true); rt.set_paint_keep_copies(true); rt.frame(0.0);
        assert!(rt.core().paint.keep.or_init().in_lifted);
        let prev1 = rt.instances.clone();
        rt.update(|s, tx| { s.early = true; tx.instant(); }); rt.frame(1.0 / 60.0);
        let p1 = rt.upload_prefix_proof().expect("lifted suffix proof");
        assert!(rt.instances.len() == prev1.len() && p1.base_stream_gen != 0 && p1.prefix_len < 4 && p1.suffix_len >= 73, "middle={middle} p1={p1:?}");
        let suf1 = rt.instances.len() - p1.suffix_len;
        assert!(same(&rt.instances[..p1.prefix_len], &prev1[..p1.prefix_len]) && same(&rt.instances[suf1..], &prev1[suf1..]));
        let prev2 = rt.instances.clone();
        rt.update(|s, tx| { s.raised = true; tx.instant(); }); rt.frame(1.0 / 60.0);
        assert_eq!((rt.instances.len(), rt.upload_prefix_proof().expect("lifted dirty proof").suffix_len), (prev2.len(), 0));
    }
}