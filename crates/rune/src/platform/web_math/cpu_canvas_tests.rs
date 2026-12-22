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
fn cpu_strip_height_caps_rows_and_bytes_and_strip_slices_cover_rects_exactly() {
    assert_eq!(CPU_IMAGE_STRIP_MAX_ROWS, 256);
    assert_eq!(CPU_IMAGE_STRIP_DESKTOP_MAX_ROWS, 512);
    assert_eq!(CPU_IMAGE_STRIP_MAX_BYTES, 4 * 1024 * 1024);
    assert_eq!(cpu_strip_height(1290, 1, true), 1);
    assert_eq!(cpu_strip_height(1290, 120, true), 120);
    assert_eq!(cpu_strip_height(1290, 256, true), 256);
    assert_eq!(cpu_strip_height(1290, 2796, true), 256);
    assert_eq!(cpu_strip_height(1290, 2796, false), 512);
    for (w, mob, desk) in [
        (0u32, 256u32, 512u32), (880, 256, 512), (1290, 256, 512), (2048, 256, 512),
        (2160, 256, 485), (2732, 256, 383), (3840, 256, 273), (4096, 256, 256),
        (4097, 255, 255), (1_048_577, 1, 1), (u32::MAX, 1, 1),
    ] {
        assert_eq!(strip_max_rows(w, true), mob, "mobile strip_max_rows({w})");
        assert_eq!(strip_max_rows(w, false), desk, "desktop strip_max_rows({w})");
    }
    let desktop: Vec<_> = dirty_rect_strip_slices(2160, 1290, [0, 0, 2160, 1290], strip_max_rows(2160, false)).collect();
    assert_eq!(desktop.iter().map(|s| s.rh).collect::<Vec<_>>(), vec![485, 485, 320]);
    assert!((2160usize * 485 * 4) <= CPU_IMAGE_STRIP_MAX_BYTES);
    let mobile_wide: Vec<_> = dirty_rect_strip_slices(2160, 1290, [0, 0, 2160, 1290], strip_max_rows(2160, true)).collect();
    assert_eq!(mobile_wide.iter().map(|s| s.rh).collect::<Vec<_>>(), vec![256, 256, 256, 256, 256, 10]);

    // Full 3x iPhone viewport (1290 x 2796): 10 strips of 256 rows + final 236-row strip = 11 chunks.
    let full: Vec<_> = dirty_rect_strip_slices(1290, 2796, [0, 0, 1290, 2796], strip_max_rows(1290, true)).collect();
    assert_eq!(full.len(), 11);
    let mut expected_y = 0u32;
    for (idx, strip) in full.iter().enumerate() {
        let expected_h = if idx < 10 { 256 } else { 236 };
        assert_eq!((strip.x0, strip.rw, strip.y0, strip.rh), (0, 1290, expected_y, expected_h));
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
            DirtyRectUpload { x0: 100, y0: 300, rw: 400, rh: 256, byte_start: 300 * 1290 * 4, byte_end: 556 * 1290 * 4 },
            DirtyRectUpload { x0: 100, y0: 556, rw: 400, rh: 256, byte_start: 556 * 1290 * 4, byte_end: 812 * 1290 * 4 },
            DirtyRectUpload { x0: 100, y0: 812, rw: 400, rh: 88, byte_start: 812 * 1290 * 4, byte_end: 900 * 1290 * 4 },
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
fn two_tier_cpu_backing_cap_matrix_upgrade_redraw_and_drift_safety() {
    use super::super::draw_mode::CpuReason;

    assert_eq!(CPU_BOOT_MAX_DPR, 1.25);
    assert_eq!(CPU_BOOT_MAX_PIXELS, 2_000_000);
    assert_eq!(CPU_PERMANENT_MAX_DPR, 4.0);
    assert_eq!(CPU_PERMANENT_SOFT_MAX_PIXELS, 8_300_000);
    assert_eq!(CPU_PERMANENT_HARD_MAX_PIXELS, 8_300_000);

    assert_eq!(CpuBackingCap::for_reason(CpuReason::PendingGpu), CpuBackingCap::Boot);
    for permanent in [
        CpuReason::CpuOnly,
        CpuReason::InitFailed,
        CpuReason::ShaderFailed,
        CpuReason::HandoverTimedOut,
        CpuReason::WebGlLost,
        CpuReason::WebGpuRecovering,
        CpuReason::WebGpuExhausted,
    ] {
        assert_eq!(CpuBackingCap::for_reason(permanent), CpuBackingCap::Permanent, "{permanent:?}");
    }
    for cap in [CpuBackingCap::Boot, CpuBackingCap::Permanent, CpuBackingCap::Native] {
        assert_eq!(cap.effective(true), cap);
        assert_eq!(cap.effective(false), CpuBackingCap::Native);
    }

    assert_eq!(cpu_backing_scale(3.0, CpuBackingCap::Boot), 1.25);
    assert_eq!(cpu_backing_scale(2.0, CpuBackingCap::Boot), 1.25);
    assert_eq!(cpu_backing_scale(1.0, CpuBackingCap::Boot), 1.0);
    assert_eq!(cpu_backing_scale(5.0, CpuBackingCap::Permanent), 4.0);
    assert_eq!(cpu_backing_scale(4.0, CpuBackingCap::Permanent), 4.0);
    assert_eq!(cpu_backing_scale(3.5, CpuBackingCap::Permanent), 3.5);
    assert_eq!(cpu_backing_scale(3.0, CpuBackingCap::Permanent), 3.0);
    assert_eq!(cpu_backing_scale(2.0, CpuBackingCap::Permanent), 2.0);
    assert_eq!(cpu_backing_scale(1.5, CpuBackingCap::Permanent), 1.5);
    assert_eq!(cpu_backing_scale(1.0, CpuBackingCap::Permanent), 1.0);
    assert_eq!(cpu_backing_scale(3.0, CpuBackingCap::Native), 3.0);
    assert!(cpu_backing_scale(f32::NAN, CpuBackingCap::Boot).is_nan());
    assert_eq!(cpu_backing_scale(f32::INFINITY, CpuBackingCap::Permanent), f32::INFINITY);

    // 3x iPhone Pro Max (440x956 @ 3x = 1320x2868, 3.79M): Boot 1.25x (550x1195), Permanent & Native 3.0x.
    let phone = (1320, 2868);
    let phone_boot_s = cpu_backing_scale_for_size(phone, 3.0, CpuBackingCap::Boot);
    let phone_perm_s = cpu_backing_scale_for_size(phone, 3.0, CpuBackingCap::Permanent);
    assert_eq!(phone_boot_s, 1.25);
    assert_eq!(phone_perm_s, 3.0);
    let phone_boot = cpu_backing_size(phone, 3.0, phone_boot_s);
    let phone_perm = cpu_backing_size(phone, 3.0, phone_perm_s);
    assert_eq!(phone_boot, (550, 1195));
    assert_eq!(phone_perm, phone);
    assert_eq!(cpu_backing_size(phone, 3.0, cpu_backing_scale_for_size(phone, 3.0, CpuBackingCap::Native)), phone);
    let phone_5x = (2060, 4575); // 412x915 @ 5x -> 4.0x (1648x3660 = 6.03M)
    assert_eq!(cpu_backing_scale_for_size(phone_5x, 5.0, CpuBackingCap::Permanent), 4.0);
    let phone_5x_perm = cpu_backing_size(phone_5x, 5.0, 4.0);
    assert_eq!(phone_5x_perm, (1648, 3660));
    let wide_5x_s = cpu_backing_scale_for_size((2500, 5500), 5.0, CpuBackingCap::Permanent);
    let wide_5x_sz = cpu_backing_size((2500, 5500), 5.0, wide_5x_s);
    assert!(wide_5x_s < 4.0 && u64::from(wide_5x_sz.0) * u64::from(wide_5x_sz.1) <= CPU_PERMANENT_HARD_MAX_PIXELS);

    // High-DPR phones (3x-3.5x), 14"/16" MBP, and 4K (1x-2x) <= 8.3M stay native 1:1 in Permanent.
    for (sz, dpr) in [
        ((1236, 2745), 3.0f32),
        ((1442, 3203), 3.5),
        ((3024, 1964), 2.0),
        ((3456, 2234), 2.0),
        ((3840, 2010), 1.25),
        ((3840, 2160), 1.0),
        ((3840, 2160), 1.25),
        ((3840, 2160), 1.5),
        ((3840, 2160), 2.0),
    ] {
        assert_eq!(cpu_backing_scale_for_size(sz, dpr, CpuBackingCap::Permanent), dpr, "{sz:?}@{dpr}");
        assert_eq!(cpu_backing_size(sz, dpr, dpr), sz, "{sz:?}@{dpr}");
    }
    // 5K @ 2x and 5K @ 3x (14.75M) stay clamped to <= 8.3M px in Permanent.
    assert!(cpu_backing_scale_for_size((5120, 2880), 2.0, CpuBackingCap::Permanent) < 2.0);
    let k5_3x_s = cpu_backing_scale_for_size((5120, 2880), 3.0, CpuBackingCap::Permanent);
    let k5_3x_sz = cpu_backing_size((5120, 2880), 3.0, k5_3x_s);
    assert!(k5_3x_s < 3.0 && u64::from(k5_3x_sz.0) * u64::from(k5_3x_sz.1) <= CPU_PERMANENT_SOFT_MAX_PIXELS);

    // Standard 1x desktop (1280 x 800): uncapped in both Boot and Permanent (no upgrade redraw).
    assert_eq!(cpu_backing_scale_for_size((1280, 800), 1.0, CpuBackingCap::Boot), 1.0);
    assert_eq!(cpu_backing_scale_for_size((1280, 800), 1.0, CpuBackingCap::Permanent), 1.0);
    assert!(!cpu_needs_backing_resize((1280, 800), (1280, 800), 1.0, CpuBackingCap::Permanent));

    // Full display matrix across Boot, Permanent, and Native.
    for (label, native_size, native_dpr, perm_ceiling) in [
        ("412x915 3x", (1236, 2745), 3.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("412x915 3.5x", (1442, 3203), 3.5f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("412x915 5x", (2060, 4575), 5.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("1920x1200 1x", (1920, 1200), 1.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("3024x1964 2x", (3024, 1964), 2.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("16\" MBP 2x", (3456, 2234), 2.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("3440x1440 1x", (3440, 1440), 1.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("iPad Pro 13 2x", (2048, 2732), 2.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("4K max 1.25x", (3840, 2010), 1.25f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("4K 1.25x", (3840, 2160), 1.25f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("4K Retina 2x", (3840, 2160), 2.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("4K 1x", (3840, 2160), 1.0f32, CPU_PERMANENT_HARD_MAX_PIXELS),
        ("5K Retina 2x", (5120, 2880), 2.0f32, CPU_PERMANENT_HARD_MAX_PIXELS),
        ("5K Retina 3x", (5120, 2880), 3.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("8K 1x", (7680, 4320), 1.0f32, CPU_PERMANENT_HARD_MAX_PIXELS),
        ("8K 2x", (7680, 4320), 2.0f32, CPU_PERMANENT_HARD_MAX_PIXELS),
        ("8K 3x", (7680, 4320), 3.0f32, CPU_PERMANENT_SOFT_MAX_PIXELS),
        ("Ultra-wide strip 1x", (10_000_000, 1), 1.0f32, CPU_PERMANENT_HARD_MAX_PIXELS),
    ] {
        let boot_s = cpu_backing_scale_for_size(native_size, native_dpr, CpuBackingCap::Boot);
        assert!(boot_s.is_finite() && boot_s > 0.0 && boot_s <= CPU_BOOT_MAX_DPR, "{label}: {boot_s}");
        let boot_sz = cpu_backing_size(native_size, native_dpr, boot_s);
        let boot_px = u64::from(boot_sz.0) * u64::from(boot_sz.1);
        assert!(boot_px <= CPU_BOOT_MAX_PIXELS, "{label}: Boot {boot_sz:?} ({boot_px})");
        let paint_w = ((native_size.0 as f32 / native_dpr) * boot_s).round().max(1.0) as u32;
        let paint_h = ((native_size.1 as f32 / native_dpr) * boot_s).round().max(1.0) as u32;
        assert!(u64::from(paint_w) * u64::from(paint_h) <= CPU_BOOT_MAX_PIXELS, "{label}: Boot paint");

        let perm_s = cpu_backing_scale_for_size(native_size, native_dpr, CpuBackingCap::Permanent);
        assert!(perm_s.is_finite() && perm_s > 0.0 && perm_s <= CPU_PERMANENT_MAX_DPR, "{label}: {perm_s}");
        let perm_sz = cpu_backing_size(native_size, native_dpr, perm_s);
        let perm_px = u64::from(perm_sz.0) * u64::from(perm_sz.1);
        assert!(perm_px <= perm_ceiling, "{label}: Permanent {perm_sz:?} ({perm_px}) > {perm_ceiling}");
        let pp_w = ((native_size.0 as f32 / native_dpr) * perm_s).round().max(1.0) as u32;
        let pp_h = ((native_size.1 as f32 / native_dpr) * perm_s).round().max(1.0) as u32;
        assert!(u64::from(pp_w) * u64::from(pp_h) <= perm_ceiling, "{label}: Permanent paint");
        assert!(cpu_needs_backing_resize(boot_sz, native_size, native_dpr, CpuBackingCap::Permanent), "{label}: upgrade");
        assert!(!cpu_needs_backing_resize(perm_sz, native_size, native_dpr, CpuBackingCap::Permanent), "{label}: steady");

        let nat_s = cpu_backing_scale_for_size(native_size, native_dpr, CpuBackingCap::Native);
        assert_eq!(nat_s, native_dpr, "{label}: Native");
        assert_eq!(cpu_backing_size(native_size, native_dpr, nat_s), native_size);
    }

    assert!(cpu_backing_scale_for_size((3840, 2160), f32::NAN, CpuBackingCap::Permanent).is_nan());
    assert_eq!(cpu_backing_scale_for_size((3840, 2160), f32::INFINITY, CpuBackingCap::Permanent), f32::INFINITY);
    assert_eq!(cpu_backing_scale_for_size((3840, 2160), 0.0, CpuBackingCap::Permanent), 0.0);

    // Upgrade redraw transitions Boot -> Permanent, stays quiet at steady Permanent or hidden (0, 0).
    assert!(cpu_needs_backing_resize(phone_boot, phone, 3.0, CpuBackingCap::Permanent));
    assert!(!cpu_needs_backing_resize(phone_perm, phone, 3.0, CpuBackingCap::Permanent));
    assert!(!cpu_needs_backing_resize(phone_perm, phone, 3.0, CpuBackingCap::Native));
    assert!(cpu_needs_backing_resize(phone_5x_perm, phone_5x, 5.0, CpuBackingCap::Native));
    assert!(!cpu_needs_backing_resize((0, 0), phone, 3.0, CpuBackingCap::Permanent));

    // Handover drift counts 1:1 native Permanent and skips mismatched capped CPU vs full-DPR GPU sizes.
    assert!(should_count_handover_drift_for_size(true, false, phone, phone));
    assert!(!should_count_handover_drift_for_size(true, false, phone_boot, phone));
    assert!(should_count_handover_drift_for_size(true, false, phone_perm, phone));
    assert!(!should_count_handover_drift_for_size(true, false, phone_5x_perm, phone_5x));
    assert!(!should_count_handover_drift_for_size(true, true, phone, phone));
    assert!(!should_count_handover_drift_for_size(false, false, phone, phone));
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
        CpuBackingCap::for_reason(super::super::draw_mode::CpuReason::PendingGpu),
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
            *strip_h = cpu_strip_height(w, h, true);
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
    assert!(!cpu_needs_backing_resize(size, NATIVE_SIZE, 1.0, CpuBackingCap::Permanent));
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
    assert_eq!(strip_h, cpu_strip_height(NATIVE_SIZE.0, NATIVE_SIZE.1, true));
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

fn scalar_swizzle_oracle(bgra_rows: &[u8], canvas_w: u32, x0: u32, rw: u32, rh: u32, transparent: bool) -> Vec<u8> {
    let mut expected = Vec::with_capacity((rw * rh * 4) as usize);
    for row in 0..rh as usize {
        for col in 0..rw as usize {
            let p = (row * canvas_w as usize + x0 as usize + col) * 4;
            let (b, g, r, a) = (bgra_rows[p], bgra_rows[p + 1], bgra_rows[p + 2], bgra_rows[p + 3]);
            if !transparent {
                expected.extend_from_slice(&[r, g, b, a]);
            } else if a == 255 {
                expected.extend_from_slice(&[r, g, b, 255]);
            } else if a == 0 {
                expected.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let a32 = u32::from(a);
                let half = a32 >> 1;
                expected.push(((u32::from(r) * 255 + half) / a32).min(255) as u8);
                expected.push(((u32::from(g) * 255 + half) / a32).min(255) as u8);
                expected.push(((u32::from(b) * 255 + half) / a32).min(255) as u8);
                expected.push(a);
            }
        }
    }
    expected
}

#[test]
fn swizzle_bgra_strip_to_rgba_matches_oracle_across_prime_widths_multi_strip_and_all_alphas() {
    let mut out = Vec::new();
    // 1. Invalid / empty / out-of-bounds / short inputs fail and clear out_rgba.
    out.extend_from_slice(&[1, 2, 3, 4]);
    assert_eq!(swizzle_bgra_strip_to_rgba(&[0; 16], 0, 0, 1, 1, false, &mut out), None);
    assert!(out.is_empty());
    assert_eq!(swizzle_bgra_strip_to_rgba(&[0; 16], 4, 0, 0, 1, false, &mut out), None);
    assert_eq!(swizzle_bgra_strip_to_rgba(&[0; 16], 4, 0, 1, 0, false, &mut out), None);
    assert_eq!(swizzle_bgra_strip_to_rgba(&[0; 16], 4, 3, 2, 1, false, &mut out), None);
    assert_eq!(swizzle_bgra_strip_to_rgba(&[0; 12], 4, 0, 4, 1, false, &mut out), None);
    assert_eq!(swizzle_bgra_strip_to_rgba(&[0; 16], 4, u32::MAX, 1, 1, false, &mut out), None);

    // 2. Prime widths (1, 3, 7, 17, 65) exercise 16B SIMD, 8B SWAR, and 4B tail in full & sub-width modes.
    for transparent in [false, true] {
        for &w in &[1u32, 3, 7, 17, 65] {
            let h = 5u32;
            let mut buf = vec![0u8; (w * h * 4) as usize];
            for (i, px) in buf.chunks_exact_mut(4).enumerate() {
                let a = match i % 7 {
                    0 => 0,
                    1 | 2 => 255,
                    _ => ((i * 37) & 0xff) as u8,
                };
                px[0] = ((i * 13 + 5) & 0xff) as u8;
                px[1] = ((i * 29 + 11) & 0xff) as u8;
                px[2] = ((i * 53 + 19) & 0xff) as u8;
                px[3] = a;
            }
            // Full-width swizzle.
            let full_n = (w * h * 4) as usize;
            assert_eq!(swizzle_bgra_strip_to_rgba(&buf, w, 0, w, h, transparent, &mut out), Some(full_n));
            assert_eq!(&out[..full_n], scalar_swizzle_oracle(&buf, w, 0, w, h, transparent).as_slice(), "full w={w} t={transparent}");
            // Sub-width slices covering odd/even offsets and widths.
            if w >= 3 {
                let x0 = 1;
                let rw = w - 2;
                let sub_n = (rw * h * 4) as usize;
                assert_eq!(swizzle_bgra_strip_to_rgba(&buf, w, x0, rw, h, transparent, &mut out), Some(sub_n));
                assert_eq!(&out[..sub_n], scalar_swizzle_oracle(&buf, w, x0, rw, h, transparent).as_slice(), "sub w={w} t={transparent}");
            }
        }
    }

    // 3. Exhaustive a in 0..=255 translucent ramp (white glow, black shadow, coral edge, junk RGB at a=0, over-clamped).
    let w = 256u32;
    let h = 4u32;
    let mut ramp = vec![0u8; (w * h * 4) as usize];
    for a in 0..256usize {
        let r0 = a * 4;
        ramp[r0..r0 + 4].copy_from_slice(&[a as u8, a as u8, a as u8, a as u8]);
        let r1 = (256 + a) * 4;
        ramp[r1..r1 + 4].copy_from_slice(&[0, 0, 0, a as u8]);
        let r2 = (512 + a) * 4;
        ramp[r2..r2 + 4].copy_from_slice(&[
            ((64 * a + 127) / 255) as u8,
            ((128 * a + 127) / 255) as u8,
            a as u8,
            a as u8,
        ]);
        let r3 = (768 + a) * 4;
        ramp[r3..r3 + 4].copy_from_slice(&[240, 200, 180, if a % 3 == 0 { 0 } else { a as u8 }]);
    }
    let ramp_n = (w * h * 4) as usize;
    assert_eq!(swizzle_bgra_strip_to_rgba(&ramp, w, 0, w, h, true, &mut out), Some(ramp_n));
    assert_eq!(&out[..ramp_n], scalar_swizzle_oracle(&ramp, w, 0, w, h, true).as_slice());
    // Verify white glow unpremultiplies cleanly to [255, 255, 255, a] and alpha=0 clears junk RGB.
    assert_eq!(&out[0..4], &[0, 0, 0, 0]);
    for a in 1..256usize {
        assert_eq!(&out[a * 4..a * 4 + 4], &[255, 255, 255, a as u8], "white glow a={a}");
    }
    assert_eq!(&out[768 * 4..768 * 4 + 4], &[0, 0, 0, 0], "alpha=0 clears non-zero premul junk");

    // 4. Multi-strip (> 256 rows) upload matches full-frame oracle pixel-for-pixel.
    let (mw, mh) = (19u32, 300u32);
    let mut tall = vec![0u8; (mw * mh * 4) as usize];
    for (i, b) in tall.iter_mut().enumerate() {
        *b = ((i * 17 + 3) & 0xff) as u8;
    }
    let mut canvas = vec![0x33u8; (mw * mh * 4) as usize];
    let strips: Vec<_> = dirty_rect_strip_slices(mw, mh, [3, 10, 16, 290], CPU_IMAGE_STRIP_MAX_ROWS).collect();
    assert_eq!(strips.len(), 2);
    for s in strips {
        assert_eq!(
            swizzle_bgra_strip_to_rgba(&tall[s.byte_start..s.byte_end], mw, s.x0, s.rw, s.rh, false, &mut out),
            Some((s.rw * s.rh * 4) as usize),
        );
        for row in 0..s.rh as usize {
            let dst = ((s.y0 as usize + row) * mw as usize + s.x0 as usize) * 4;
            let src = row * s.rw as usize * 4;
            canvas[dst..dst + s.rw as usize * 4].copy_from_slice(&out[src..src + s.rw as usize * 4]);
        }
    }
    let full_expected = scalar_swizzle_oracle(&tall, mw, 0, mw, mh, false);
    for y in 0..mh as usize {
        for x in 0..mw as usize {
            let p = (y * mw as usize + x) * 4;
            if (3..16).contains(&x) && (10..290).contains(&y) {
                assert_eq!(&canvas[p..p + 4], &full_expected[p..p + 4], "strip ({x},{y})");
            } else {
                assert_eq!(&canvas[p..p + 4], &[0x33; 4], "untouched ({x},{y})");
            }
        }
    }
}

#[cfg(feature = "cpu-boot")]
#[test]
fn scroll_frame_direct_rect_upload_matches_full_framebuffer_without_self_blit() {
    use crate::pixels::ImageAtlas;
    use crate::render::{Instance, KIND_RECT, NO_CLIP};
    use crate::text::Atlas;

    let make_rect = |bounds: [f32; 4], fill: [f32; 4], clip: [f32; 4]| Instance {
        rect: bounds,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    };

    let (w, h) = (320u32, 320u32);
    let clip = [8.0f32, 48.0, 312.0, 272.0];
    let clear = [0.08, 0.09, 0.12, 1.0];
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let build_scene = |scroll_y: f32| {
        let mut out = Vec::new();
        out.push(make_rect([0.0, 0.0, w as f32, h as f32], clear, NO_CLIP));
        out.push(make_rect([0.0, 0.0, w as f32, clip[1]], [0.12, 0.14, 0.18, 1.0], NO_CLIP));
        for i in 0..32u32 {
            let y = clip[1] + 6.0 + i as f32 * 40.0 - scroll_y;
            let fill = [
                0.15 + ((i * 29) % 70) as f32 / 100.0,
                0.15 + ((i * 53) % 70) as f32 / 100.0,
                0.18 + ((i * 71) % 70) as f32 / 100.0,
                1.0,
            ];
            out.push(make_rect([clip[0] + 8.0, y, clip[2] - clip[0] - 16.0, 32.0], fill, clip));
        }
        out.push(make_rect([0.0, clip[3], w as f32, h as f32 - clip[3]], [0.12, 0.14, 0.18, 1.0], NO_CLIP));
        out
    };

    let mut painter = CpuPainter::new(1);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let mut virtual_canvas = vec![0u8; (w * h * 4) as usize];
    let mut strip = Vec::new();
    let mut saw_scroll = false;

    for offset in [0.0f32, 32.0, 74.0, 130.0, 88.0, 16.0] {
        let instances = build_scene(offset);
        let scene = Scene::new(&instances, &atlas, &images, (w, h), clear).srgb_blend(true);
        let painted = painter.paint(&scene, &mut Target::new(&mut bgra, w, h)).expect("scroll paint");
        if painted.scrolled.is_some() {
            saw_scroll = true;
        }
        // Replay ONLY `&painted.rects` via strip swizzle (ZERO drawImage self-blit!).
        for &rect in &painted.rects {
            for u in dirty_rect_strip_slices(w, h, rect, CPU_IMAGE_STRIP_MAX_ROWS) {
                assert_eq!(swizzle_bgra_strip_to_rgba(&bgra[u.byte_start..u.byte_end], w, u.x0, u.rw, u.rh, false, &mut strip), Some((u.rw * u.rh * 4) as usize));
                for row in 0..u.rh as usize {
                    let dst = ((u.y0 as usize + row) * w as usize + u.x0 as usize) * 4;
                    let src = row * u.rw as usize * 4;
                    virtual_canvas[dst..dst + u.rw as usize * 4].copy_from_slice(&strip[src..src + u.rw as usize * 4]);
                }
            }
        }
        let expected = scalar_swizzle_oracle(&bgra, w, 0, w, h, false);
        assert_eq!(virtual_canvas, expected, "virtual canvas must match framebuffer bit-for-bit at offset {offset}");
    }
    assert!(saw_scroll, "expected painter to trigger internal scroll shift on at least one step");
}

#[test]
fn tall_island_hard_cap_and_fractional_dpr_rounding_match_paint_at_scale() {
    // 1. Tall 440 x 5000 CSS island at DPR 3 whose host size was clamped to 4096 px tall:
    // computing scale against clamped `(1320, 4096)` would keep `3.0x` and let the full `440 x 5000`
    // viewport reach `1320 x 15000 = 19.8M` px (> 8.3M cap). Using `cpu_effective_native_size` keeps
    // the actual painted buffer strictly within the 8.3M soft and hard limits.
    let clamped_host = (1320u32, 4096u32);
    let tall_vp = (440.0f32, 5000.0f32);
    let paint_native = cpu_effective_native_size(clamped_host, tall_vp, 3.0);
    assert_eq!(paint_native, (1320, 15_000));
    let tall_scale = cpu_backing_scale_for_size(paint_native, 3.0, CpuBackingCap::Permanent);
    assert!(tall_scale < 2.0, "440x5000@3x must scale below 2.0x, got {tall_scale}");
    let tall_size = cpu_backing_size(paint_native, 3.0, tall_scale);
    let tall_px = u64::from(tall_size.0) * u64::from(tall_size.1);
    assert!(tall_px <= CPU_PERMANENT_SOFT_MAX_PIXELS, "tall island {tall_size:?} ({tall_px} px) > 8.3M");
    assert!(tall_px <= CPU_PERMANENT_HARD_MAX_PIXELS, "tall island {tall_size:?} ({tall_px} px) > 8.3M");

    let mut tall_rt = Runtime::new(
        (),
        |_, _| el().size(440.0, 5000.0).fill(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 }),
        tall_vp,
        Env::new(true, 3.0),
    );
    tall_rt.frame(0.0);
    let tall_scaled = tall_rt.core_mut().paint_at_scale(tall_scale).expect("tall island paint_at_scale");
    assert_eq!(tall_scaled.size, tall_size);
    assert!(u64::from(tall_scaled.size.0) * u64::from(tall_scaled.size.1) <= CPU_PERMANENT_HARD_MAX_PIXELS);
    assert!(!cpu_needs_backing_resize(tall_scaled.size, paint_native, 3.0, CpuBackingCap::Permanent));

    // 2. Fractional DPR rounding parity: `(927, 1800)` stays native at `2.4x` in Permanent, while
    // `native_scale = 4.8` -> Permanent `4.0x` must compute `(772, 1500)` identically in both
    // `cpu_backing_size` and `paint_at_scale` so `cpu_needs_backing_resize` never redraws spuriously.
    let frac_native = (927u32, 1800u32);
    assert_eq!(cpu_backing_scale_for_size(frac_native, 2.4, CpuBackingCap::Permanent), 2.4);
    let frac_scale = cpu_backing_scale_for_size(frac_native, 4.8, CpuBackingCap::Permanent);
    assert_eq!(frac_scale, 4.0);
    let frac_size = cpu_backing_size(frac_native, 4.8, frac_scale);
    assert_eq!(frac_size, (772, 1500));

    const FRAC_VP: (f32, f32) = (927.0 / 4.8, 1800.0 / 4.8);
    let mut frac_rt = Runtime::new(
        (),
        |_, _| el().size(FRAC_VP.0, FRAC_VP.1).fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 }),
        FRAC_VP,
        Env::new(true, 4.8),
    );
    frac_rt.frame(0.0);
    let frac_scaled = frac_rt.core_mut().paint_at_scale(frac_scale).expect("fractional 4.8->4.0 paint_at_scale");
    assert_eq!(frac_scaled.size, (772, 1500));
    assert_eq!(frac_scaled.size, frac_size);
    assert!(!cpu_needs_backing_resize(frac_scaled.size, frac_native, 4.8, CpuBackingCap::Permanent));
}
