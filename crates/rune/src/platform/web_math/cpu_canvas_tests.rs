use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
use crate::{Color, Env, Runtime, el};
use super::*;

#[test]
fn dirty_rect_row_slice_clamps_bounds_and_computes_tight_row_range() {
    assert_eq!(
        dirty_rect_row_slice(2560, 1600, [0, 0, 2560, 1600]),
        Some(DirtyRectUpload {
            x0: 0,
            y0: 0,
            rw: 2560,
            rh: 1600,
            byte_start: 0,
            byte_end: 2560 * 1600 * 4,
        }),
    );
    assert_eq!(
        dirty_rect_row_slice(100, 80, [16, 10, 48, 30]),
        Some(DirtyRectUpload {
            x0: 16,
            y0: 10,
            rw: 32,
            rh: 20,
            byte_start: 10 * 100 * 4,
            byte_end: 30 * 100 * 4,
        }),
    );
    // Out-of-bounds end clamps to canvas extents.
    assert_eq!(
        dirty_rect_row_slice(64, 32, [32, 16, 128, 64]),
        Some(DirtyRectUpload {
            x0: 32,
            y0: 16,
            rw: 32,
            rh: 16,
            byte_start: 16 * 64 * 4,
            byte_end: 32 * 64 * 4,
        }),
    );
    // Empty or inverted rects return None.
    assert_eq!(dirty_rect_row_slice(64, 32, [10, 10, 10, 20]), None);
    assert_eq!(dirty_rect_row_slice(64, 32, [20, 10, 10, 20]), None);
    assert_eq!(dirty_rect_row_slice(64, 32, [64, 0, 80, 32]), None);
}

#[test]
fn cpu_strip_height_caps_at_256_rows_and_strip_slices_cover_rects_exactly() {
    assert_eq!(CPU_IMAGE_STRIP_MAX_ROWS, 256);
    assert_eq!(cpu_strip_height(1), 1);
    assert_eq!(cpu_strip_height(120), 120);
    assert_eq!(cpu_strip_height(256), 256);
    assert_eq!(cpu_strip_height(2796), 256);

    // Full 3x iPhone viewport (1290 x 2796): 10 strips of 256 rows + final 236-row strip = 11 chunks.
    let full: Vec<_> = dirty_rect_strip_slices(1290, 2796, [0, 0, 1290, 2796], CPU_IMAGE_STRIP_MAX_ROWS).collect();
    assert_eq!(full.len(), 11);
    let mut expected_y = 0u32;
    for (idx, strip) in full.iter().enumerate() {
        let expected_h = if idx < 10 { 256 } else { 236 };
        assert_eq!(strip.x0, 0);
        assert_eq!(strip.rw, 1290);
        assert_eq!(strip.y0, expected_y);
        assert_eq!(strip.rh, expected_h);
        assert!(strip.rh <= CPU_IMAGE_STRIP_MAX_ROWS);
        assert_eq!(strip.byte_start, expected_y as usize * 1290 * 4);
        assert_eq!(strip.byte_end, (expected_y + expected_h) as usize * 1290 * 4);
        expected_y += expected_h;
    }
    assert_eq!(expected_y, 2796);

    // Partial dirty rect with non-zero x0 and y0 spanning 3 strips: [100, 300, 500, 900) on 1290 x 2796.
    let partial: Vec<_> = dirty_rect_strip_slices(1290, 2796, [100, 300, 500, 900], CPU_IMAGE_STRIP_MAX_ROWS).collect();
    assert_eq!(
        partial,
        vec![
            DirtyRectUpload {
                x0: 100,
                y0: 300,
                rw: 400,
                rh: 256,
                byte_start: 300 * 1290 * 4,
                byte_end: 556 * 1290 * 4,
            },
            DirtyRectUpload {
                x0: 100,
                y0: 556,
                rw: 400,
                rh: 256,
                byte_start: 556 * 1290 * 4,
                byte_end: 812 * 1290 * 4,
            },
            DirtyRectUpload {
                x0: 100,
                y0: 812,
                rw: 400,
                rh: 88,
                byte_start: 812 * 1290 * 4,
                byte_end: 900 * 1290 * 4,
            },
        ],
    );

    // Exact multiple of 256 rows and out-of-bounds clamping produce exact non-empty strips.
    let exact: Vec<_> = dirty_rect_strip_slices(64, 600, [8, 12, 80, 524], CPU_IMAGE_STRIP_MAX_ROWS).collect();
    assert_eq!(exact.len(), 2);
    assert_eq!((exact[0].x0, exact[0].y0, exact[0].rw, exact[0].rh), (8, 12, 56, 256));
    assert_eq!((exact[1].x0, exact[1].y0, exact[1].rw, exact[1].rh), (8, 268, 56, 256));

    // Empty, inverted, out-of-bounds, or zero-height strip cap yield zero slices.
    assert!(dirty_rect_strip_slices(64, 64, [10, 10, 10, 20], 256).next().is_none());
    assert!(dirty_rect_strip_slices(64, 64, [0, 0, 64, 64], 0).next().is_none());
}

#[test]
fn classify_cpu_needs_gpu_degrades_all_degradable_and_holds_non_degradable() {
    for reason in [
        NeedsGpu::LinearBlend,
        NeedsGpu::NativeSurface,
        NeedsGpu::LayerBlur,
        NeedsGpu::ElementShader,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
        NeedsGpu::Effect,
    ] {
        assert_eq!(
            classify_cpu_needs_gpu(reason),
            WebCpuNeedsGpuAction::PaintDegraded(reason),
        );
    }
    for reason in [
        NeedsGpu::SlugText,
        NeedsGpu::OutlineGlyph,
        NeedsGpu::UnknownKind,
        NeedsGpu::Target,
    ] {
        assert_eq!(
            classify_cpu_needs_gpu(reason),
            WebCpuNeedsGpuAction::HoldPreviousFrame(reason),
        );
    }
}

#[test]
fn needs_gpu_log_mask_reports_each_reason_once() {
    let mut mask = NeedsGpuLogMask::default();
    assert!(mask.note(NeedsGpu::LayerBlur));
    assert!(!mask.note(NeedsGpu::LayerBlur));
    assert!(mask.note(NeedsGpu::ElementShader));
    assert!(!mask.note(NeedsGpu::ElementShader));
    assert!(mask.note(NeedsGpu::TurnedLayer));
    assert!(!mask.note(NeedsGpu::TurnedLayer));
    assert!(mask.note(NeedsGpu::SlugText));
    assert!(!mask.note(NeedsGpu::SlugText));
}

#[test]
fn handover_drift_and_pending_gpu_gating_respect_degraded_and_blocked_frames() {
    assert!(should_count_handover_drift(true, false));
    assert!(!should_count_handover_drift(true, true));
    assert!(!should_count_handover_drift(false, false));
    assert!(!should_count_handover_drift(false, true));

    use super::super::draw_mode::CpuReason;

    // Normal CPU-first (Auto and Gpu) waits for frame 1 to present before taking GPU.
    let boot = WebDrawMode::Cpu(CpuReason::PendingGpu);
    for start in [WebStart::CpuFirst, WebStart::CpuFirstGpu] {
        assert!(!can_take_pending_gpu(false, false, start, boot, false));
        assert!(can_take_pending_gpu(true, false, start, boot, false));
        // Non-degradable NeedsGpu on frame 1 unblocks GPU takeover so the page does not deadlock blank.
        assert!(can_take_pending_gpu(false, true, start, boot, false));
        // Non-PendingGpu CPU pages never take initial GPU unless WebGL2 is restoring.
        let lost = WebDrawMode::Cpu(CpuReason::WebGlLost);
        assert!(!can_take_pending_gpu(true, true, start, lost, false));
        assert!(can_take_pending_gpu(true, false, start, lost, true));
    }
}

#[test]
fn pending_gpu_gating_must_not_change_across_all_neighbouring_flags() {
    use super::super::draw_mode::CpuReason;

    let all_modes = [
        WebDrawMode::Cpu(CpuReason::PendingGpu),
        WebDrawMode::Cpu(CpuReason::CpuOnly),
        WebDrawMode::Cpu(CpuReason::InitFailed),
        WebDrawMode::Cpu(CpuReason::ShaderFailed),
        WebDrawMode::Cpu(CpuReason::HandoverTimedOut),
        WebDrawMode::Cpu(CpuReason::WebGlLost),
        WebDrawMode::Cpu(CpuReason::WebGpuRecovering),
        WebDrawMode::Cpu(CpuReason::WebGpuExhausted),
        WebDrawMode::HandingOver,
        WebDrawMode::Gpu,
        WebDrawMode::ContextLost,
        WebDrawMode::TerminalFailed,
        WebDrawMode::Moving,
    ];
    // Exhaustive truth-table guard matching origin/dev's `failed: bool` gating:
    // - Neither presented nor cpu_blocked_on_gpu never takes GPU (even while restoring).
    // - Non-CpuFirst (CpuOnly / GpuFirst) never takes initial GPU, only WebGL2 restore.
    // - Draw states outside Cpu | ContextLost never take GPU even while webgl_restoring.
    for presented in [false, true] {
        for cpu_blocked_on_gpu in [false, true] {
            for start in [WebStart::CpuFirst, WebStart::CpuFirstGpu, WebStart::CpuOnly, WebStart::GpuFirst] {
                for mode in all_modes {
                    for webgl_restoring in [false, true] {
                        let is_cpu_first = start.is_cpu_first();
                        let cpu_not_failed = mode == WebDrawMode::Cpu(CpuReason::PendingGpu);
                        let is_cpu_or_context_lost =
                            matches!(mode, WebDrawMode::Cpu(_) | WebDrawMode::ContextLost);
                        let expected = (presented || cpu_blocked_on_gpu)
                            && ((is_cpu_first && cpu_not_failed)
                                || (webgl_restoring && is_cpu_or_context_lost));
                        assert_eq!(
                            can_take_pending_gpu(
                                presented,
                                cpu_blocked_on_gpu,
                                start,
                                mode,
                                webgl_restoring,
                            ),
                            expected,
                            "mismatch for ({presented}, {cpu_blocked_on_gpu}, {start:?}, {mode:?}, {webgl_restoring})",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn degraded_fallback_paints_live_blurred_scene_without_freezing() {
    let mut rt = Runtime::new(
        0u8,
        |step, _| {
            let color = if *step == 0 {
                Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 }
            } else {
                Color { r: 0.2, g: 0.2, b: 0.9, a: 1.0 }
            };
            el().size(32.0, 32.0).fill(color).blur(6.0)
        },
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 32 * 32 * 4];

    // Frame 1 (red blurred box): exact returns NeedsGpu::LayerBlur, degraded paints red live.
    rt.frame(0.0);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (32, 32), rt.clear_color());
    let err = painter.paint(&scene, &mut Target::new(&mut buf, 32, 32)).unwrap_err();
    assert_eq!(classify_cpu_needs_gpu(err), WebCpuNeedsGpuAction::PaintDegraded(NeedsGpu::LayerBlur));
    let painted1 = painter.paint(&scene.degraded(true), &mut Target::new(&mut buf, 32, 32)).expect("degraded frame 1");
    assert!(!painted1.rects.is_empty());
    let first_px = [buf[0], buf[1], buf[2], buf[3]];
    assert!(first_px[2] > first_px[0], "expected red-dominant BGRA pixel, got {first_px:?}");

    // Frame 2 (blue blurred box): must update pixels instead of freezing on frame 1.
    rt.state = 1;
    rt.invalidate();
    rt.settle_all();
    rt.frame(0.016);
    let scene2 = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (32, 32), rt.clear_color());
    let err2 = painter.paint(&scene2, &mut Target::new(&mut buf, 32, 32)).unwrap_err();
    assert_eq!(classify_cpu_needs_gpu(err2), WebCpuNeedsGpuAction::PaintDegraded(NeedsGpu::LayerBlur));
    let painted2 = painter.paint(&scene2.degraded(true), &mut Target::new(&mut buf, 32, 32)).expect("degraded frame 2");
    assert!(!painted2.rects.is_empty());
    let second_px = [buf[0], buf[1], buf[2], buf[3]];
    assert!(second_px[0] > second_px[2], "expected blue-dominant BGRA pixel, got {second_px:?}");
}

#[test]
fn pending_gpu_boot_dpr_and_pixel_cap_bounds_backing_buffer_and_upgrades_on_permanent_cpu() {
    use super::super::draw_mode::CpuReason;

    assert_eq!(CPU_BOOT_MAX_DPR, 1.25);
    assert_eq!(CPU_BOOT_MAX_PIXELS, 2_000_000);
    assert!(cpu_reason_caps_boot_dpr(CpuReason::PendingGpu));
    for permanent in [
        CpuReason::CpuOnly,
        CpuReason::InitFailed,
        CpuReason::ShaderFailed,
        CpuReason::HandoverTimedOut,
        CpuReason::WebGlLost,
        CpuReason::WebGpuRecovering,
        CpuReason::WebGpuExhausted,
    ] {
        assert!(!cpu_reason_caps_boot_dpr(permanent), "{permanent:?} must render at full native DPR");
    }

    // High-DPR displays cap at 1.25x only while temporary boot cap is active.
    assert_eq!(cpu_backing_scale(3.0, true), 1.25);
    assert_eq!(cpu_backing_scale(2.5, true), 1.25);
    assert_eq!(cpu_backing_scale(2.0, true), 1.25);
    assert_eq!(cpu_backing_scale(1.5, true), 1.25);
    assert_eq!(cpu_backing_scale(1.25, true), 1.25);
    assert_eq!(cpu_backing_scale(1.0, true), 1.0);
    assert_eq!(cpu_backing_scale(3.0, false), 3.0);
    assert_eq!(cpu_backing_scale(2.0, false), 2.0);
    assert!(cpu_backing_scale(f32::NAN, true).is_nan());
    assert_eq!(cpu_backing_scale(f32::INFINITY, true), f32::INFINITY);

    // 3x iPhone Pro Max (440 x 956 CSS pt -> 1320 x 2868 native px): capped at 1.25x -> 550 x 1195
    // (657,250 px, ~2.5 MiB vs 14.4 MiB native).
    let native_phone = (1320, 2868);
    let phone_boot_scale = cpu_backing_scale_for_size(native_phone, 3.0, true);
    assert_eq!(phone_boot_scale, 1.25);
    let capped_phone = cpu_backing_size(native_phone, 3.0, phone_boot_scale);
    assert_eq!(capped_phone, (550, 1195));
    assert!(u64::from(capped_phone.0) * u64::from(capped_phone.1) <= CPU_BOOT_MAX_PIXELS);
    assert_eq!(
        cpu_backing_size(native_phone, 3.0, cpu_backing_scale_for_size(native_phone, 3.0, false)),
        native_phone,
    );

    // Standard 1x desktop (1280 x 800 = 1.02M px): stays uncapped at 1.0x (no scaled repaint).
    assert_eq!(cpu_backing_scale_for_size((1280, 800), 1.0, true), 1.0);
    assert_eq!(cpu_backing_size((1280, 800), 1.0, 1.0), (1280, 800));

    // High-resolution and wide displays (WUXGA, MacBook 14" 2x, ultrawide, iPad Pro, 4K, 5K, 8K,
    // and extreme aspect ratios) stay strictly within <= 2.0M physical pixels (for both
    // `cpu_backing_size` and `paint_at_scale` rounding) while PendingGpu is active, then upgrade
    // to full native DPR on permanent CPU fallback.
    for (label, native_size, native_dpr) in [
        ("1920x1200 1x", (1920, 1200), 1.0f32),
        ("3024x1964 2x", (3024, 1964), 2.0f32),
        ("3440x1440 1x", (3440, 1440), 1.0f32),
        ("iPad Pro 13 2x", (2048, 2732), 2.0f32),
        ("4K Retina 2x", (3840, 2160), 2.0f32),
        ("4K 1x", (3840, 2160), 1.0f32),
        ("5K Retina 2x", (5120, 2880), 2.0f32),
        ("5K Retina 3x", (5120, 2880), 3.0f32),
        ("8K 1x", (7680, 4320), 1.0f32),
        ("8K 2x", (7680, 4320), 2.0f32),
        ("8K 3x", (7680, 4320), 3.0f32),
        ("Ultra-wide strip 1x", (10_000_000, 1), 1.0f32),
    ] {
        let boot_scale = cpu_backing_scale_for_size(native_size, native_dpr, true);
        assert!(boot_scale.is_finite() && boot_scale > 0.0 && boot_scale <= CPU_BOOT_MAX_DPR, "{label}: {boot_scale}");
        let capped = cpu_backing_size(native_size, native_dpr, boot_scale);
        assert!(capped.0 >= 1 && capped.1 >= 1, "{label}: {capped:?}");
        let px = u64::from(capped.0) * u64::from(capped.1);
        assert!(
            px <= CPU_BOOT_MAX_PIXELS,
            "{label}: PendingGpu backing {capped:?} ({px} px) exceeded {CPU_BOOT_MAX_PIXELS}",
        );
        let paint_w = ((native_size.0 as f32 / native_dpr) * boot_scale).round().max(1.0) as u32;
        let paint_h = ((native_size.1 as f32 / native_dpr) * boot_scale).round().max(1.0) as u32;
        let paint_px = u64::from(paint_w) * u64::from(paint_h);
        assert!(
            paint_px <= CPU_BOOT_MAX_PIXELS,
            "{label}: paint_at_scale target ({paint_w}, {paint_h}) ({paint_px} px) exceeded {CPU_BOOT_MAX_PIXELS}",
        );
        assert!(cpu_needs_dpr_upgrade_redraw(capped, native_size), "{label}: must upgrade on permanent fallback");
        // Permanent CPU fallback restores full native DPR and native pixel dimensions.
        let full_scale = cpu_backing_scale_for_size(native_size, native_dpr, false);
        assert_eq!(full_scale, native_dpr, "{label}: permanent CPU fallback must restore full DPR");
        assert_eq!(cpu_backing_size(native_size, native_dpr, full_scale), native_size);
    }

    // Invalid scales pass through safely without panicking.
    assert!(cpu_backing_scale_for_size((3840, 2160), f32::NAN, true).is_nan());
    assert_eq!(cpu_backing_scale_for_size((3840, 2160), f32::INFINITY, true), f32::INFINITY);
    assert_eq!(cpu_backing_scale_for_size((3840, 2160), 0.0, true), 0.0);

    // Upgrade redraw triggers when permanent fallback leaves a boot-capped size behind.
    assert!(cpu_needs_dpr_upgrade_redraw(capped_phone, native_phone));
    assert!(!cpu_needs_dpr_upgrade_redraw(native_phone, native_phone));
    assert!(!cpu_needs_dpr_upgrade_redraw((0, 0), native_phone));

    // Handover drift skips mismatched boot-capped CPU vs full-DPR GPU buffer sizes.
    assert!(should_count_handover_drift_for_size(true, false, native_phone, native_phone));
    assert!(!should_count_handover_drift_for_size(true, false, capped_phone, native_phone));
    assert!(!should_count_handover_drift_for_size(true, true, native_phone, native_phone));
    assert!(!should_count_handover_drift_for_size(false, false, native_phone, native_phone));
}

#[test]
fn paint_at_scale_renders_capped_boot_cpu_frame_while_preserving_3x_runtime_scale() {
    let mut rt = Runtime::new(
        (),
        |_, _| el().size(40.0, 20.0).fill(Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }),
        (40.0, 20.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().env.scale, 3.0);

    let boot_scale = cpu_backing_scale_for_size(
        (120, 60),
        rt.core().env.scale,
        cpu_reason_caps_boot_dpr(super::super::draw_mode::CpuReason::PendingGpu),
    );
    assert_eq!(boot_scale, 1.25);
    let scaled = rt.core_mut().paint_at_scale(boot_scale).expect("1.25x boot paint");
    assert_eq!(scaled.size, (50, 25));
    assert_eq!(scaled.scale, 1.25);
    assert_eq!(rt.core().env.scale, 3.0, "boot cap must keep runtime CSS/input scale at native 3.0x");

    let mut painter = CpuPainter::new(1);
    let mut boot_buf = vec![0u8; 50 * 25 * 4];
    let scene = Scene::new(
        &scaled.instances,
        &rt.core().text.atlas,
        &rt.core().images,
        scaled.size,
        rt.core().clear_color(),
    )
    .srgb_blend(scaled.srgb_blend)
    .fade_stops(scaled.fade_stops)
    .backdrop_filters(&scaled.backdrop_filters)
    .lcd(false);
    let painted = painter.paint(&scene, &mut Target::new(&mut boot_buf, 50, 25)).expect("1.25x CPU paint");
    assert!(!painted.rects.is_empty());
    assert_eq!(boot_buf[3], 255);

    // Recording presented damage at effective_scale (1.25x) reports exact logical CSS points
    // ([0, 0, 40, 20]) instead of shrinking by native 3.0x scale.
    rt.core_mut().record_presented_damage_u32_at_scale(&painted.rects, scaled.scale);
    assert_eq!(
        rt.frame_damage().presented,
        Some(crate::runtime::PresentedDamage::Rects(vec![[0.0, 0.0, 40.0, 20.0]])),
    );
    rt.core_mut().record_presented_damage_u32_at_scale(&[[10, 5, 35, 20]], scaled.scale);
    assert_eq!(
        rt.frame_damage().presented,
        Some(crate::runtime::PresentedDamage::Rects(vec![[8.0, 4.0, 20.0, 12.0]])),
    );
}

#[test]
fn cpu_canvas_hide_releases_backing_and_next_paint_reallocates_cleanly() {
    const NATIVE_SIZE: (u32, u32) = (240, 120);
    let mut rt = Runtime::new(
        (),
        |_, _| {
            crate::col()
                .size(NATIVE_SIZE.0 as f32, NATIVE_SIZE.1 as f32)
                .fill(Color { r: 0.12, g: 0.18, b: 0.28, a: 1.0 })
                .child(
                    crate::text("Resume after tab hide")
                        .key("label")
                        .font(crate::TextStyle::new(16.0, 500.0))
                        .color(Color { r: 0.95, g: 0.96, b: 0.98, a: 1.0 }),
                )
        },
        (NATIVE_SIZE.0 as f32, NATIVE_SIZE.1 as f32),
        Env::new(true, 1.0),
    );
    crate::render::cpu_boot::attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);

    let mut painter = CpuPainter::new(1);
    let mut size = (0u32, 0u32);
    let mut buffer = Vec::<u8>::new();
    let mut strip_h = 0u32;

    let paint_once = |rt: &mut Runtime<()>,
                      painter: &mut CpuPainter,
                      size: &mut (u32, u32),
                      buffer: &mut Vec<u8>,
                      strip_h: &mut u32| {
        let (w, h) = NATIVE_SIZE;
        let resized = *size != (w, h);
        if resized {
            buffer.clear();
            buffer.resize(w as usize * h as usize * 4, 0);
            *strip_h = cpu_strip_height(h);
            painter.forget();
            *size = (w, h);
        }
        painter.fill_masks(&mut rt.core_mut().text.atlas);
        let core = rt.core();
        let scene = Scene::new(
            &core.instances,
            &core.text.atlas,
            &core.images,
            (w, h),
            core.clear_color(),
        )
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops())
        .backdrop_filters(core.backdrop_filters())
        .lcd(false);
        let painted = painter
            .paint(&scene, &mut Target::new(buffer, w, h))
            .expect("CPU paint");
        let plan = painter.upload_plan(&painted, (w, h));
        (resized, plan.blit.is_some(), plan.present_rects.to_vec())
    };

    let (resized_initial, blit_initial, rects_initial) =
        paint_once(&mut rt, &mut painter, &mut size, &mut buffer, &mut strip_h);
    assert!(resized_initial);
    assert!(!blit_initial);
    assert!(!rects_initial.is_empty());
    assert_eq!(size, NATIVE_SIZE);
    assert_eq!(strip_h, NATIVE_SIZE.1.min(CPU_IMAGE_STRIP_MAX_ROWS));
    let before_hide = buffer.clone();
    let resets_before = rt.core().text.atlas.resets();
    let outline_gen_before = rt.core().text.atlas.outlines.generation();

    // Hide: exact commit_hidden() + CpuCanvas::give_back(true) contract.
    {
        let core = rt.core_mut();
        core.drop_images();
        core.rest();
        core.release_hidden();
        let _ = painter.give_back(true, &mut core.text.atlas.resident_caches);
    }
    buffer = Vec::new();
    size = (0, 0);
    strip_h = 0;

    assert_eq!(buffer.capacity(), 0, "BGRA framebuffer freed on tab hide");
    assert_eq!(size, (0, 0), "backing size zeroed so next paint reallocates canvas + buffer");
    assert_eq!(strip_h, 0);
    assert!(!cpu_needs_dpr_upgrade_redraw(size, NATIVE_SIZE));
    assert!(!should_count_handover_drift_for_size(true, false, size, NATIVE_SIZE));
    assert_eq!(rt.core().text.atlas.data.capacity(), 0);
    assert!(rt.core().text.atlas.resets() > resets_before);
    assert!(rt.core().text.atlas.outlines.generation() > outline_gen_before);
    assert!(rt.core().commit.dirty);

    // Resume: next frame rebuilds text/atlas, triggers reallocation, uploads without self-blit,
    // and reproduces the pre-hide framebuffer bit-for-bit.
    rt.frame(1.0 / 60.0);
    let (resized_resume, blit_resume, rects_resume) =
        paint_once(&mut rt, &mut painter, &mut size, &mut buffer, &mut strip_h);
    assert!(resized_resume, "resumed paint must detect size == (0, 0) != (w, h)");
    assert!(!blit_resume, "resumed paint must not self-blit from a cleared 0x0 canvas");
    assert_eq!(size, NATIVE_SIZE);
    assert_eq!(strip_h, cpu_strip_height(NATIVE_SIZE.1));
    let strips: Vec<_> = rects_resume
        .iter()
        .flat_map(|&r| dirty_rect_strip_slices(NATIVE_SIZE.0, NATIVE_SIZE.1, r, CPU_IMAGE_STRIP_MAX_ROWS))
        .collect();
    assert!(!strips.is_empty());
    assert_eq!(buffer, before_hide, "resumed CPU framebuffer must match pre-hide frame");
}

#[test]
fn cpu_canvas_failed_strip_alloc_rolls_back_and_retry_repaints_all_tiles() {
    assert_eq!(plan_cpu_backing_prep((0, 0), (240, 120), false), CpuBackingPrep::ResizeAndReset);
    assert_eq!(plan_cpu_backing_prep((240, 120), (240, 120), true), CpuBackingPrep::Keep);
    assert_eq!(
        plan_cpu_backing_prep((240, 120), (240, 120), false),
        CpuBackingPrep::ReallocStripAndForget,
    );
    assert_eq!(plan_cpu_backing_prep((240, 120), (320, 120), true), CpuBackingPrep::ResizeAndReset);

    const NATIVE_SIZE: (u32, u32) = (240, 120);
    let mut rt = Runtime::new(
        (),
        |_, _| {
            crate::col()
                .size(NATIVE_SIZE.0 as f32, NATIVE_SIZE.1 as f32)
                .fill(Color { r: 0.14, g: 0.22, b: 0.34, a: 1.0 })
                .child(
                    crate::text("Strip retry")
                        .key("retry-label")
                        .font(crate::TextStyle::new(16.0, 500.0))
                        .color(Color { r: 0.96, g: 0.96, b: 0.98, a: 1.0 }),
                )
        },
        (NATIVE_SIZE.0 as f32, NATIVE_SIZE.1 as f32),
        Env::new(true, 1.0),
    );
    crate::render::cpu_boot::attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);

    let mut painter = CpuPainter::new(1);
    let mut size = (0u32, 0u32);
    let mut buffer = Vec::<u8>::new();
    let mut has_strip = false;
    let mut canvas_size = (0u32, 0u32);

    let try_paint = |rt: &mut Runtime<()>,
                     painter: &mut CpuPainter,
                     size: &mut (u32, u32),
                     buffer: &mut Vec<u8>,
                     has_strip: &mut bool,
                     canvas_size: &mut (u32, u32),
                     allow_strip_alloc: bool|
     -> Result<Vec<[u32; 4]>, NeedsGpu> {
        let (w, h) = NATIVE_SIZE;
        match plan_cpu_backing_prep(*size, (w, h), *has_strip) {
            CpuBackingPrep::ResizeAndReset => {
                *canvas_size = (w, h);
                painter.forget();
                *has_strip = allow_strip_alloc;
                if !*has_strip {
                    *buffer = Vec::new();
                    *size = (0, 0);
                    *canvas_size = (0, 0);
                    return Err(NeedsGpu::Target);
                }
                buffer.clear();
                buffer.resize(w as usize * h as usize * 4, 0);
                *size = (w, h);
            }
            CpuBackingPrep::ReallocStripAndForget => {
                painter.forget();
                *has_strip = allow_strip_alloc;
                if !*has_strip {
                    *size = (0, 0);
                    return Err(NeedsGpu::Target);
                }
            }
            CpuBackingPrep::Keep => {}
        }
        painter.fill_masks(&mut rt.core_mut().text.atlas);
        let core = rt.core();
        let scene = Scene::new(
            &core.instances,
            &core.text.atlas,
            &core.images,
            (w, h),
            core.clear_color(),
        )
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops())
        .backdrop_filters(core.backdrop_filters())
        .lcd(false);
        let painted = painter.paint(&scene, &mut Target::new(buffer, w, h))?;
        let plan = painter.upload_plan(&painted, (w, h));
        let rects = plan.present_rects.to_vec();
        rt.core_mut().record_presented_damage_u32_at_scale(&rects, 1.0);
        Ok(rects)
    };

    // Initial visible frame paints and caches all tiles.
    let initial = try_paint(
        &mut rt,
        &mut painter,
        &mut size,
        &mut buffer,
        &mut has_strip,
        &mut canvas_size,
        true,
    )
    .expect("initial paint");
    assert!(!initial.is_empty());
    let before_hide = buffer.clone();

    // Tab hide releases buffer, strip, and canvas size.
    {
        let core = rt.core_mut();
        core.drop_images();
        core.rest();
        core.release_hidden();
        let _ = painter.give_back(true, &mut core.text.atlas.resident_caches);
    }
    buffer = Vec::new();
    size = (0, 0);
    has_strip = false;
    canvas_size = (0, 0);

    // Resume attempt 1: strip allocation fails — must roll back size/canvas/buffer and return Err
    // without leaving committed tile hashes or presenting a blank frame.
    rt.frame(1.0 / 60.0);
    let err = try_paint(
        &mut rt,
        &mut painter,
        &mut size,
        &mut buffer,
        &mut has_strip,
        &mut canvas_size,
        false,
    )
    .unwrap_err();
    assert_eq!(err, NeedsGpu::Target);
    assert_eq!(size, (0, 0));
    assert_eq!(canvas_size, (0, 0));
    assert_eq!(buffer.capacity(), 0);
    assert!(!has_strip);

    // Resume attempt 2: strip allocation succeeds — must repaint 100% of tiles (full viewport rect)
    // and restore the exact pre-hide framebuffer.
    let retry = try_paint(
        &mut rt,
        &mut painter,
        &mut size,
        &mut buffer,
        &mut has_strip,
        &mut canvas_size,
        true,
    )
    .expect("retry paint");
    assert_eq!(size, NATIVE_SIZE);
    assert_eq!(canvas_size, NATIVE_SIZE);
    assert!(has_strip);
    assert_eq!(retry, initial, "retry must repaint the full cold tile set");
    assert_eq!(buffer, before_hide);
}

#[test]
fn inline_and_island_resolve_web_start_and_in_place_canvas_policy() {
    use crate::{CpuFirst, GpuLossPolicy};

    // Inline embedded canvases and islands honor CpuFirst::Only (and RUNE_CPU_FIRST=only).
    assert_eq!(
        resolve_web_start(CpuFirst::Only, None, false, true, GpuLossPolicy::Recover, false),
        WebStart::CpuOnly,
    );
    assert_eq!(
        resolve_web_start(CpuFirst::Auto, Some("only"), false, true, GpuLossPolicy::Recover, false),
        WebStart::CpuOnly,
    );
    assert_eq!(
        resolve_web_start(CpuFirst::Gpu, Some("ONLY"), false, true, GpuLossPolicy::Recover, false),
        WebStart::CpuOnly,
    );
    assert_eq!(
        resolve_web_start(CpuFirst::Off, Some("only"), false, true, GpuLossPolicy::Recover, false),
        WebStart::CpuOnly,
    );

    // Inline Auto/Gpu/Off (and env overrides off/auto/gpu) stay GPU-first.
    for mode in [CpuFirst::Auto, CpuFirst::Gpu, CpuFirst::Off] {
        assert_eq!(
            resolve_web_start(mode, None, false, true, GpuLossPolicy::Recover, false),
            WebStart::GpuFirst,
        );
    }
    for env in ["0", "off", "auto", "gpu", "prefer-gpu"] {
        assert_eq!(
            resolve_web_start(CpuFirst::Only, Some(env), false, true, GpuLossPolicy::Recover, false),
            WebStart::GpuFirst,
            "inline RUNE_CPU_FIRST={env} overrides CpuFirst::Only",
        );
    }

    // Document pages, GpuLossPolicy::Terminal, and explicit caller GPU always start GPU-first.
    assert_eq!(
        resolve_web_start(CpuFirst::Only, Some("only"), true, false, GpuLossPolicy::Recover, false),
        WebStart::GpuFirst,
    );
    assert_eq!(
        resolve_web_start(CpuFirst::Only, Some("only"), true, true, GpuLossPolicy::Recover, false),
        WebStart::GpuFirst,
    );
    assert_eq!(
        resolve_web_start(CpuFirst::Only, Some("only"), false, true, GpuLossPolicy::Terminal, false),
        WebStart::GpuFirst,
    );
    assert_eq!(
        resolve_web_start(CpuFirst::Only, Some("only"), false, true, GpuLossPolicy::Recover, true),
        WebStart::GpuFirst,
    );

    // Inline CpuOnly paints directly onto the host <canvas> without opacity:0 underlay hand-off.
    assert!(cpu_canvas_in_place(WebStart::CpuOnly, true));
    assert!(!hide_host_canvas_for_underlay(WebStart::CpuOnly, true));

    // Full-window CPU starts still use an underlay canvas under an opacity:0 GPU canvas.
    for start in [WebStart::CpuFirst, WebStart::CpuFirstGpu, WebStart::CpuOnly] {
        assert!(!cpu_canvas_in_place(start, false), "{start:?} full-window");
        assert!(hide_host_canvas_for_underlay(start, false), "{start:?} full-window");
    }

    // GpuFirst never uses in-place CPU canvas or opacity:0 underlay hiding.
    for embedded in [false, true] {
        assert!(!cpu_canvas_in_place(WebStart::GpuFirst, embedded));
        assert!(!hide_host_canvas_for_underlay(WebStart::GpuFirst, embedded));
    }

    // CpuOnly never caps boot DPR and never takes a pending GPU.
    let reason = CpuReason::for_start(WebStart::CpuOnly);
    assert_eq!(reason, CpuReason::CpuOnly);
    assert!(!cpu_reason_caps_boot_dpr(reason));
    assert!(!can_take_pending_gpu(true, false, WebStart::CpuOnly, WebDrawMode::Cpu(reason), false));
    assert!(!can_take_pending_gpu(false, true, WebStart::CpuOnly, WebDrawMode::Cpu(reason), false));
}

#[test]
fn plan_cpu_backing_prep_with_dom_resets_when_host_canvas_dimensions_drift() {
    assert_eq!(
        plan_cpu_backing_prep_with_dom((640, 400), (640, 400), (640, 400), true),
        CpuBackingPrep::Keep,
    );
    assert_eq!(
        plan_cpu_backing_prep_with_dom((640, 400), (640, 400), (640, 400), false),
        CpuBackingPrep::ReallocStripAndForget,
    );
    // Even if cached size matches target, a DOM width/height mismatch (for example an in-place
    // inline canvas mutated by winit or host CSS/DOM) forces full ResizeAndReset.
    assert_eq!(
        plan_cpu_backing_prep_with_dom((640, 400), (300, 150), (640, 400), true),
        CpuBackingPrep::ResizeAndReset,
    );
    assert_eq!(
        plan_cpu_backing_prep_with_dom((640, 400), (0, 0), (640, 400), true),
        CpuBackingPrep::ResizeAndReset,
    );
    assert_eq!(
        plan_cpu_backing_prep_with_dom((640, 400), (800, 480), (800, 480), true),
        CpuBackingPrep::ResizeAndReset,
    );
}

#[test]
fn inline_cpu_only_resize_dpr_partial_dirty_transparent_and_unmount_cycle() {
    let mut rt = Runtime::new(
        false,
        |&active, _| {
            let dot = if active {
                Color { r: 0.95, g: 0.30, b: 0.20, a: 1.0 }
            } else {
                Color { r: 0.20, g: 0.70, b: 0.40, a: 1.0 }
            };
            crate::col()
                .size(320.0, 200.0)
                .fill(Color { r: 0.10, g: 0.14, b: 0.22, a: 0.5 })
                .child(el().key("badge").size(24.0, 24.0).fill(dot))
        },
        (320.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.core_mut().transparent = true;
    rt.core_mut().set_renderer_kind(crate::RendererKind::Cpu);
    crate::render::cpu_boot::attach_text(&mut rt.core_mut().text.atlas);

    let mut painter = CpuPainter::new(1);
    let mut size = (0u32, 0u32);
    let mut dom_size = (300u32, 150u32); // Default HTML <canvas> attributes before mount.
    let mut has_strip = false;
    let mut buffer = Vec::<u8>::new();

    let paint = |rt: &mut Runtime<bool>,
                 painter: &mut CpuPainter,
                 size: &mut (u32, u32),
                 dom_size: &mut (u32, u32),
                 has_strip: &mut bool,
                 buffer: &mut Vec<u8>,
                 target: (u32, u32)| {
        let cap_boot = cpu_reason_caps_boot_dpr(CpuReason::CpuOnly);
        assert!(!cap_boot);
        let backing_scale = cpu_backing_scale_for_size(target, rt.core().env.scale, cap_boot);
        assert_eq!(backing_scale, rt.core().env.scale);
        let prep = plan_cpu_backing_prep_with_dom(*size, *dom_size, target, *has_strip);
        if prep == CpuBackingPrep::ResizeAndReset {
            *dom_size = target;
            painter.forget();
            *has_strip = true;
            buffer.clear();
            buffer.resize(target.0 as usize * target.1 as usize * 4, 0);
            *size = target;
        }
        painter.fill_masks(&mut rt.core_mut().text.atlas);
        let core = rt.core();
        let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, target, core.clear_color())
            .srgb_blend(core.srgb_blend())
            .fade_stops(core.fade_stops())
            .backdrop_filters(core.backdrop_filters())
            .lcd(false);
        let painted = painter.paint(&scene, &mut Target::new(buffer, target.0, target.1)).expect("inline CPU paint");
        let plan = painter.upload_plan(&painted, target);
        // Transparent inline canvases skip opaque drawImage self-blits and upload present_rects.
        let uploads: Vec<_> = plan
            .present_rects
            .iter()
            .flat_map(|&r| dirty_rect_strip_slices(target.0, target.1, r, CPU_IMAGE_STRIP_MAX_ROWS))
            .collect();
        (prep, uploads)
    };

    // 1. Initial frame at DPR 2 (640x400 physical): full resize + paint; translucent alpha preserved.
    rt.frame(0.0);
    let (prep0, uploads0) = paint(&mut rt, &mut painter, &mut size, &mut dom_size, &mut has_strip, &mut buffer, (640, 400));
    assert_eq!(prep0, CpuBackingPrep::ResizeAndReset);
    assert_eq!(dom_size, (640, 400));
    assert!(!uploads0.is_empty());
    // Bottom-right translucent background pixel has alpha ~128 (0.5), not forced opaque 255.
    let bg_alpha = buffer[(399 * 640 + 639) * 4 + 3];
    assert!((120..=136).contains(&bg_alpha), "expected ~0.5 translucent alpha, got {bg_alpha}");

    // 2. Localized state update: only the badge region uploads (far smaller than full 640x400 canvas).
    rt.update(|active, _| *active = true);
    rt.frame(1.0 / 60.0);
    let (prep1, uploads1) = paint(&mut rt, &mut painter, &mut size, &mut dom_size, &mut has_strip, &mut buffer, (640, 400));
    assert_eq!(prep1, CpuBackingPrep::Keep);
    let dirty_px: u64 = uploads1.iter().map(|u| u64::from(u.rw) * u64::from(u.rh)).sum();
    assert!(dirty_px > 0 && dirty_px < 640 * 400 / 2, "expected partial dirty upload, got {dirty_px} px");

    // 3. DPR + CSS resize (1.5x at 400x240 -> 600x360 physical): full resize and repaint.
    rt.core_mut().set_viewport((400.0, 240.0), 1.5);
    rt.frame(1.0 / 60.0);
    let (prep2, uploads2) = paint(&mut rt, &mut painter, &mut size, &mut dom_size, &mut has_strip, &mut buffer, (600, 360));
    assert_eq!(prep2, CpuBackingPrep::ResizeAndReset);
    assert_eq!(size, (600, 360));
    assert_eq!(dom_size, (600, 360));
    assert!(!uploads2.is_empty());

    // 4. Unmount / give_back(true) releases framebuffer and clears backing dimensions cleanly.
    let _ = painter.give_back(true, &mut rt.core_mut().text.atlas.resident_caches);
    buffer = Vec::new();
    size = (0, 0);
    dom_size = (0, 0);
    has_strip = false;
    assert_eq!(buffer.capacity(), 0);
    assert_eq!(plan_cpu_backing_prep_with_dom(size, dom_size, (600, 360), has_strip), CpuBackingPrep::ResizeAndReset);
}
