//! Regression tests verifying whole-pixel scroll snapping, visible `PaintKeep` shift-reuse,
//! and `loop_step_checked` parity under atlas-only font smoothing (`FontSmoothing::On`) vs
//! continuous sub-pixel outline gliding under `FontSmoothing::WindfoilChromium`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::TEST_SCROLL_PIXEL_SNAP;
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, FontSmoothing, GesturePhase, Runtime, ScrollSpec, TextStyle, WheelCurve,
    WheelEvent, col, el, text,
};

struct ScopedScrollPixelSnap(Option<Option<bool>>);

impl ScopedScrollPixelSnap {
    fn set(val: Option<bool>) -> Self {
        let prev = TEST_SCROLL_PIXEL_SNAP.with(|c| c.replace(Some(val)));
        Self(prev)
    }
}

impl Drop for ScopedScrollPixelSnap {
    fn drop(&mut self) {
        TEST_SCROLL_PIXEL_SNAP.with(|c| c.set(self.0));
    }
}

fn whole(v: f32) -> bool {
    v.fract() == 0.0
}

fn fill_y_by_alpha<S: 'static>(rt: &Runtime<S>, alpha: f32) -> f32 {
    rt.instances
        .iter()
        .find(|i| i.params[1] == KIND_RECT && (i.fill[3] - alpha).abs() < 0.02)
        .unwrap_or_else(|| panic!("missing KIND_RECT with alpha ~ {alpha}"))
        .rect[1]
}

#[test]
fn atlas_smoothing_snaps_scroll_pose_while_windfoil_keeps_subpixel_outlines() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..10).map(|i| {
                let alpha = if i == 4 { 0.85 } else { 0.25 };
                el().key(format!("row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: alpha })
                    .child(
                        text(format!("Atlas snap row {i:02}"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false); // EG1-PR8: asserts legacy PaintKeep shifted_hits
    let _default_env = ScopedScrollPixelSnap::set(None);
    let mut atlas_rt = Runtime::new((), view, (280.0, 220.0), Env::new(true, 1.5));
    atlas_rt.set_system_reduced_motion(false);
    atlas_rt.set_font_smoothing(FontSmoothing::On);
    atlas_rt.text.atlas.outlines.set_support(Support::Drawn);
    atlas_rt.set_paint_keep_strict(true);
    atlas_rt.frame(0.0);
    atlas_rt.pointer_move(120.0, 110.0);
    atlas_rt.frame(1.0 / 60.0);

    let atlas_idx = atlas_rt.tree.find_slot(|n| n.named("scroll")).unwrap();
    let mut prev_y = fill_y_by_alpha(&atlas_rt, 0.85);
    let mut visible_shift_frames = 0usize;
    for step in 0..10 {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        atlas_rt.wheel_event(WheelEvent::new(0.0, -0.5).at(120.0, 110.0).precise(true).phase(phase));
        atlas_rt.frame(1.0 / 60.0);
        assert!(
            !atlas_rt.paint.inh_cold_of(&atlas_rt.paint.inh_scratch[atlas_idx]).rigid_gliding[1],
            "FontSmoothing::On step={step} must stay snapped (rigid_gliding == false)"
        );
        let y = fill_y_by_alpha(&atlas_rt, 0.85);
        assert!(whole(y), "FontSmoothing::On step={step} must snap to whole px (got {y})");
        let glyphs: Vec<_> = atlas_rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty(), "FontSmoothing::On step={step} must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "FontSmoothing::On step={step} must stay on Emit::Atlas"
        );
        let shifted = atlas_rt.paint_keep_last_kept().saturating_sub(atlas_rt.paint.keep.or_init().unshifted_kept);
        // Only 1 of the 10 rows (2 nodes) starts offscreen, so >= 4 shifted nodes proves visible
        // text rows shift-copied cleanly under strict self-check.
        if y != prev_y && shifted >= 4 {
            visible_shift_frames += 1;
        }
        assert_eq!(atlas_rt.paint_keep_mismatches(), 0, "FontSmoothing::On step={step}");
        prev_y = y;
    }
    assert!(
        visible_shift_frames >= 5,
        "FontSmoothing::On snapped scroll must shift-copy visible rows (got {visible_shift_frames})"
    );
    assert!(
        atlas_rt.paint.keep.or_init().stats.shifted_hits > 0,
        "FontSmoothing::On snapped scroll must record PaintKeep shifted_hits"
    );

    let mut wf_rt = Runtime::new((), view, (280.0, 220.0), Env::new(true, 1.5));
    wf_rt.set_system_reduced_motion(false);
    wf_rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    wf_rt.text.atlas.outlines.set_support(Support::Drawn);
    wf_rt.set_paint_keep_strict(true);
    wf_rt.frame(0.0);
    wf_rt.pointer_move(120.0, 110.0);
    wf_rt.frame(1.0 / 60.0);

    let wf_idx = wf_rt.tree.find_slot(|n| n.named("scroll")).unwrap();
    let mut frac_outlines = 0usize;
    for step in 0..10 {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        wf_rt.wheel_event(WheelEvent::new(0.0, -0.5).at(120.0, 110.0).precise(true).phase(phase));
        wf_rt.frame(1.0 / 60.0);
        assert!(wf_rt.paint.inh_cold_of(&wf_rt.paint.inh_scratch[wf_idx]).rigid_gliding[1]);
        let glyphs: Vec<_> = wf_rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty(), "WindfoilChromium step={step} must emit glyphs");
        if !whole(fill_y_by_alpha(&wf_rt, 0.85)) && glyphs.iter().all(|g| g.radii[3] == 1.0) {
            frac_outlines += 1;
        }
        assert_eq!(wf_rt.paint_keep_mismatches(), 0, "WindfoilChromium step={step}");
    }
    assert!(
        frac_outlines >= 4,
        "WindfoilChromium slow scroll must keep subpixel outline gliding (got {frac_outlines})"
    );
}

#[test]
fn atlas_smoothing_wheel_ease_keeps_snapped_loop_step_checked_parity() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const DT: f64 = 1.0 / 120.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .w_full()
            .pt(130.0)
            .gap(12.0)
            .child(
                el().key("card-a")
                    .size(260.0, 36.0)
                    .fill(Color { r: 0.25, g: 0.45, b: 0.75, a: 0.85 })
                    .child(
                        text("Atlas card A")
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    ),
            )
            .child(
                el().key("card-b")
                    .size(260.0, 36.0)
                    .fill(Color { r: 0.35, g: 0.55, b: 0.45, a: 0.65 })
                    .child(
                        text("Atlas card B")
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    ),
            )
            .child(el().key("spacer").size(10.0, 320.0))
            .child(el().key("off-1").size(260.0, 48.0).fill(Color::WHITE.alpha(0.3)))
            .child(el().key("off-2").size(260.0, 120.0).fill(Color::WHITE.alpha(0.3)));
        col().size(340.0, 360.0).child(
            col().key("vp")
                .size(300.0, 340.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let mut rt = Runtime::new((), view, (340.0, 360.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(WheelCurve::Chromium);
    rt.set_font_smoothing(FontSmoothing::On);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt.frame(DT);

    let vp_idx = rt.tree.find_slot(|n| n.named("vp")).unwrap();
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(150.0, 150.0).notch(true));
    rt.frame(DT);
    assert!(
        !rt.paint.inh_cold_of(&rt.paint.inh_scratch[vp_idx]).rigid_gliding[1],
        "FontSmoothing::On Chromium t=0 frame must start snapped"
    );

    let mut checked_hits = 0usize;
    for step in 1..=36 {
        let res = rt.core_mut().loop_step_checked(DT);
        let moving = rt.frame(DT);
        let cur_gliding = rt.paint.inh_cold_of(&rt.paint.inh_scratch[vp_idx]).rigid_gliding[1];
        assert!(
            !cur_gliding,
            "step={step}: FontSmoothing::On WheelEase must stay snapped across slow and fast speeds"
        );
        assert!(
            whole(fill_y_by_alpha(&rt, 0.85)),
            "step={step}: FontSmoothing::On WheelEase card must stay on whole device pixel"
        );
        let glyphs: Vec<_> = rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty(), "step={step}: FontSmoothing::On WheelEase must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "step={step}: FontSmoothing::On WheelEase must stay on Emit::Atlas"
        );
        if res == Err("checked against an ordinary frame") {
            assert_eq!(
                rt.core_mut().loop_checked(),
                Some((0, 0.0)),
                "step={step}: atlas-mode loop_step_checked diverged from ordinary build"
            );
            checked_hits += 1;
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "step={step}: PaintKeep mismatch");
        if !moving {
            break;
        }
    }
    assert!(
        checked_hits >= 10,
        "expected FontSmoothing::On loop_step_checked hits across WheelEase (got {checked_hits})"
    );
}
#[test]
fn fractional_zoom_stick_bottom_virtual_rows_hydration_and_wheel_notch_keep_parity() {
    use crate::render::Instance;
    use crate::runtime::gesture_dispatch::WheelStart;
    use crate::{App, AppSpec, GrowthSpec, Mods};

    const SIZE: (f32, f32) = (360.0, 420.0);
    const DT: f64 = 1.0 / 60.0;
    const CASES: [(f32, usize, bool); 5] = [
        (14.0 / 13.0, 12, false),
        (15.0 / 13.0, 12, true),
        (17.0 / 13.0, 12, false),
        (1.25, 12, false),
        (15.0 / 13.0, 160, true),
    ];

    struct State {
        zoom: f32,
        count: usize,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        let chrome = Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 };
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(el().key("top-chrome").w_full().h(76.0).fill(chrome))
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(
                        col()
                            .key("vlist")
                            .w_full()
                            .gap(4.0)
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                s.count,
                                32.0,
                                |_: &State, i| format!("row-{i}").into(),
                                |_: &State, i| {
                                    col()
                                        .w_full()
                                        .min_h(32.0)
                                        .padding(4.0)
                                        .fill(Color { r: 0.18, g: 0.22, b: 0.28, a: 0.9 })
                                        .child(
                                            text(format!("Virtual row {i:03} fractional zoom"))
                                                .wrap()
                                                .w_full()
                                                .font(TextStyle::new(13.0, 400.0))
                                                .color(Color::WHITE),
                                        )
                                },
                            ),
                    ),
            )
            .child(el().key("bottom-chrome").w_full().h(48.0).fill(chrome))
    }

    let make_rt = |zoom: f32| {
        let mut rt = App::new(AppSpec::without_init("paint-keep-fractional-zoom", SIZE, view))
            .with_state(State { zoom, count: 0 })
            .font_smoothing(FontSmoothing::WindfoilChromium)
            .headless_runtime(SIZE, Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_wheel_glide(true);
        rt.text.atlas.outlines.set_support(Support::Drawn);
        rt
    };

    let assert_parity = |copied: &Runtime<State>, fresh: &Runtime<State>, label: &str| {
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&copied.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "{label}: copied instances differ from fresh paint",
        );
        assert_eq!(copied.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
        assert_eq!(copied.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn differ");
    };

    let scroll_y = |rt: &Runtime<State>| {
        let id = rt.tree.iter_nodes().find(|n| n.named("vp")).unwrap().id;
        rt.scroll.scrolls[&id].offset
    };

    let _default_env = ScopedScrollPixelSnap::set(None);
    for (zoom, count, check_twin) in CASES {
        let mut strict = make_rt(zoom);
        strict.set_paint_keep_strict(true);
        let mut twin = check_twin.then(|| {
            let mut copied = make_rt(zoom);
            copied.set_paint_keep_copies(true);
            (copied, make_rt(zoom))
        });
        let (mut strict_max_kept, mut copied_max_kept) = (0usize, 0usize);
        let mut step_all = |strict: &mut Runtime<State>,
                            twin: &mut Option<(Runtime<State>, Runtime<State>)>,
                            dt: f64| {
            strict.frame(dt);
            strict_max_kept = strict_max_kept.max(strict.paint_keep_last_kept());
            if let Some((copied, fresh)) = twin.as_mut() {
                copied.frame(dt);
                copied_max_kept = copied_max_kept.max(copied.paint_keep_last_kept());
                fresh.core_mut().paint.keep.or_insert().off_once = true;
                fresh.frame(dt);
            }
        };

        step_all(&mut strict, &mut twin, 0.0);
        strict.pointer_move(120.0, 180.0);
        if let Some((copied, fresh)) = twin.as_mut() {
            copied.pointer_move(120.0, 180.0);
            fresh.pointer_move(120.0, 180.0);
        }
        step_all(&mut strict, &mut twin, DT);

        strict.update(|s, _| s.count = count);
        if let Some((copied, fresh)) = twin.as_mut() {
            copied.update(|s, _| s.count = count);
            fresh.update(|s, _| s.count = count);
        }
        for step in 0..60 {
            step_all(&mut strict, &mut twin, DT);
            assert_eq!(strict.paint_keep_mismatches(), 0, "zoom={zoom} count={count} hydrate={step}");
        }
        for step in 0..60 {
            let twin_anim = twin.as_ref().is_some_and(|(c, f)| c.animating || f.animating);
            if !strict.animating && !twin_anim {
                break;
            }
            step_all(&mut strict, &mut twin, DT);
            assert_eq!(strict.paint_keep_mismatches(), 0, "zoom={zoom} count={count} settle={step}");
        }
        step_all(&mut strict, &mut twin, DT);
        assert_eq!(strict.paint_keep_mismatches(), 0, "zoom={zoom} count={count} rest");
        if let Some((copied, fresh)) = twin.as_ref() {
            assert_parity(copied, fresh, &format!("zoom={zoom} count={count} rest"));
        }

        let vp_idx = strict.tree.find_slot(|n| n.named("vp")).unwrap();
        assert_eq!(
            strict.paint.inh_cold_of(&strict.paint.inh_scratch[vp_idx]).rigid_gliding,
            [false, false],
            "zoom={zoom} count={count}: resting stick_bottom viewport must clear rigid_gliding",
        );
        let glyphs: Vec<_> = strict
            .instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Glyph))
            .collect();
        assert!(!glyphs.is_empty(), "zoom={zoom} count={count}: expected glyphs at rest");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "zoom={zoom} count={count}: resting glyphs must return to Emit::Atlas",
        );

        for dy in [60.0_f32, -60.0] {
            let before_y = scroll_y(&strict);
            strict.core_mut().wheel_notch(120.0, 180.0, dy, Mods::default(), false, WheelStart::Unknown);
            if let Some((copied, fresh)) = twin.as_mut() {
                copied.core_mut().wheel_notch(120.0, 180.0, dy, Mods::default(), false, WheelStart::Unknown);
                fresh.core_mut().wheel_notch(120.0, 180.0, dy, Mods::default(), false, WheelStart::Unknown);
            }
            step_all(&mut strict, &mut twin, 0.0);
            assert_eq!(strict.paint_keep_mismatches(), 0, "zoom={zoom} count={count} dy={dy} dt=0");
            if let Some((copied, fresh)) = twin.as_ref() {
                assert_parity(copied, fresh, &format!("zoom={zoom} count={count} dy={dy} dt=0"));
            }
            for step in 1..=30 {
                step_all(&mut strict, &mut twin, DT);
                assert_eq!(strict.paint_keep_mismatches(), 0, "zoom={zoom} count={count} dy={dy} step={step}");
                if let Some((copied, fresh)) = twin.as_ref() {
                    assert_parity(copied, fresh, &format!("zoom={zoom} count={count} dy={dy} step={step}"));
                }
            }
            let after_y = scroll_y(&strict);
            let moved_expected = if dy > 0.0 { after_y < before_y - 1.0 } else { after_y > before_y + 1.0 };
            assert!(
                moved_expected,
                "zoom={zoom} count={count} dy={dy}: wheel_notch must move scroll offset (before={before_y}, after={after_y})",
            );
        }
        assert!(strict_max_kept > 0, "zoom={zoom} count={count}: expected PaintKeep hits");
        if check_twin {
            assert!(copied_max_kept > 0, "zoom={zoom} count={count}: expected PaintKeep copies");
        }
    }
}
