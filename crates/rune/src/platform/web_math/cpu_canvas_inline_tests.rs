use crate::platform::web_math::raf_wake::{WebRafEvent, initial_web_raf_state, step_web_occluded, step_web_raf};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::window::{Rest, RestEffect, RestEvent};
use crate::{Color, Env, Runtime, el};
use rune_present::pacing::frame_cap::FrameCap;

use super::*;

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
    // Explicit App::with_gpu overrides both builder CpuFirst::Only and RUNE_CPU_FIRST=only.
    assert_eq!(
        resolve_web_start(CpuFirst::Only, None, false, true, GpuLossPolicy::Recover, true),
        WebStart::GpuFirst,
    );
    assert_eq!(
        resolve_web_start(CpuFirst::Auto, Some("only"), false, true, GpuLossPolicy::Recover, true),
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

    // CpuOnly uses the permanent CPU cap (never the temporary boot cap) and never takes a pending GPU.
    let reason = CpuReason::for_start(WebStart::CpuOnly);
    assert_eq!(reason, CpuReason::CpuOnly);
    assert_eq!(CpuBackingCap::for_reason(reason), CpuBackingCap::Permanent);
    assert!(!can_take_pending_gpu(true, false, WebStart::CpuOnly, WebDrawMode::Cpu(reason), false));
    assert!(!can_take_pending_gpu(false, true, WebStart::CpuOnly, WebDrawMode::Cpu(reason), false));
}

#[test]
fn check_in_place_2d_context_rejects_locked_or_mismatched_alpha_canvas() {
    // Missing 2D context (e.g. canvas already locked to WebGPU or WebGL2) yields an actionable error.
    let locked = check_in_place_2d_context(false, None, false).unwrap_err();
    assert!(locked.contains("2D context"), "unexpected error: {locked}");
    assert!(locked.contains("fresh <canvas>"), "unexpected error: {locked}");

    // Matching alpha (or omitted getContextAttributes) succeeds.
    assert!(check_in_place_2d_context(true, Some(false), false).is_ok());
    assert!(check_in_place_2d_context(true, Some(true), true).is_ok());
    assert!(check_in_place_2d_context(true, None, false).is_ok());
    assert!(check_in_place_2d_context(true, None, true).is_ok());

    // Remounting with flipped transparency on the same <canvas> fails with a clear diagnostic.
    let opaque_to_transparent = check_in_place_2d_context(true, Some(false), true).unwrap_err();
    assert!(opaque_to_transparent.contains("alpha: false"), "unexpected error: {opaque_to_transparent}");
    assert!(opaque_to_transparent.contains("fresh <canvas>"), "unexpected error: {opaque_to_transparent}");

    let transparent_to_opaque = check_in_place_2d_context(true, Some(true), false).unwrap_err();
    assert!(transparent_to_opaque.contains("alpha: true"), "unexpected error: {transparent_to_opaque}");
    assert!(transparent_to_opaque.contains("fresh <canvas>"), "unexpected error: {transparent_to_opaque}");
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
fn occlusion_release_without_cached_layers_forces_full_repaint_on_reveal() {
    // Visible idle rest (all = false) with no cache eviction does not force a redraw.
    assert_eq!(
        plan_cpu_give_back(false, false),
        CpuGiveBackOutcome { evicted_caches: false, cleared_backing: false },
    );
    // Unseen/occluded give_back(true) clears the 2D backing store to 0x0 even with zero cached
    // layers evicted, so callers must mark covered dirty for reveal.
    assert_eq!(
        plan_cpu_give_back(true, false),
        CpuGiveBackOutcome { evicted_caches: false, cleared_backing: true },
    );

    // Build an idle inline island with no cached layers and no images.
    let mut rt = Runtime::new(
        (),
        |_, _| {
            crate::col()
                .size(200.0, 120.0)
                .fill(Color { r: 0.18, g: 0.36, b: 0.54, a: 1.0 })
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_renderer_kind(crate::RendererKind::Cpu);
    crate::render::cpu_boot::attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);

    let mut painter = CpuPainter::new(1);
    let mut size = (200u32, 120u32);
    let mut buffer = vec![0u8; 200 * 120 * 4];
    {
        let core = rt.core();
        let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, size, core.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buffer, size.0, size.1)).expect("initial paint");
    }
    let before_occlude = buffer.clone();

    let now = crate::time::now();
    let mut raf = initial_web_raf_state(false, false);
    let mut cap = FrameCap::new(None, None, true);
    let mut rest = Rest::default();
    let _ = crate::window::rest::step(&mut rest, RestEvent::Drew { now, low: false });

    // Occluded(true): Rest emits GiveBackAll, CpuPainter evicts zero cached layers, yet backing
    // store is cleared to (0, 0), so handle_occluded marks CoveredDirty.
    let occlude = step_web_occluded(&mut raf, &mut cap, &mut rest, true, false, false);
    assert!(occlude.rest_effects.into_iter().any(|e| e == RestEffect::GiveBackAll));
    let evicted = painter.give_back(true, &mut rt.core_mut().text.atlas.resident_caches);
    assert!(!evicted, "plain island has no cached layers to evict");
    let outcome = plan_cpu_give_back(true, evicted);
    assert!(outcome.cleared_backing);
    buffer = Vec::new();
    size = (0, 0);
    if outcome.cleared_backing {
        let _ = step_web_raf(&mut raf, WebRafEvent::CoveredDirty);
    }

    // Occluded(false): reveal MUST request a redraw so the cleared 0x0 canvas repaints immediately.
    let reveal = step_web_occluded(&mut raf, &mut cap, &mut rest, false, false, false);
    assert!(reveal.reveal_redraw, "clearing CPU backing on occlusion must mark reveal_redraw");
    assert!(cpu_reveal_needs_redraw(reveal.reveal_redraw, size, false, false));

    // Even if Rest was already Unseen (e.g. tab hidden before occlusion) so base reveal_redraw is
    // false, cpu_reveal_needs_redraw still demands a redraw when visible and backing is 0x0,
    // while suppressing spurious wakes while hidden or suspended.
    assert!(cpu_reveal_needs_redraw(false, (0, 0), false, false));
    assert!(!cpu_reveal_needs_redraw(false, (0, 0), true, false));
    assert!(!cpu_reveal_needs_redraw(false, (0, 0), false, true));
    assert!(!cpu_reveal_needs_redraw(false, (200, 120), false, false));

    // Repaint after reveal restores the exact pre-occlusion framebuffer.
    assert_eq!(plan_cpu_backing_prep_with_dom(size, (0, 0), (200, 120), false), CpuBackingPrep::ResizeAndReset);
    size = (200, 120);
    buffer.resize(200 * 120 * 4, 0);
    painter.forget();
    {
        let core = rt.core();
        let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, size, core.clear_color());
        painter.paint(&scene, &mut Target::new(&mut buffer, size.0, size.1)).expect("reveal paint");
    }
    assert_eq!(buffer, before_occlude);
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
        let cap = CpuBackingCap::for_reason(CpuReason::CpuOnly);
        assert_eq!(cap, CpuBackingCap::Permanent);
        let backing_scale = cpu_backing_scale_for_size(target, rt.core().env.scale, cap);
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
        // Web CPU canvases always upload painted.rects directly without canvas self-blits.
        let uploads: Vec<_> = painted
            .rects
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