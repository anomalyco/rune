//! Regression tests for visible sparse page-0 reclamation redraws, mid-prepare GPU mask eviction
//! recovery, and `Retire::trim_unused` atlas row synchronization + empty-page epoch clearing.

use std::sync::Arc;

use super::app::{TypedWindowApp, WindowApp, give_back_app, memory_warning_app};
use crate::compose::draw_default_ui;
use crate::text::outline::{OutlineStore, WIDTH as OUTLINE_WIDTH};
use crate::render::residency::ResidencyDetail;
use crate::render::{ATLAS_START_ROWS, Gpu, OFFSCREEN_FORMAT, Renderer};
use crate::runtime::{Env, Runtime, Waker};
use crate::window::retire::Retire;
use crate::{App, AppSpec, FontSmoothing, Icon, el, text};

const TALL_ICON: Icon = Icon {
    name: "tall-reclaim-box",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

fn render_until_settled<S: 'static>(app: &mut TypedWindowApp<S>) {
    for _ in 0..4 {
        let mut animating = false;
        app.with_driver(&mut |core, driver| {
            animating = core.frame(driver, 0.0);
        });
        if !animating && !app.rt().stale() {
            return;
        }
    }
}

/// Drives page 0 to `>= 512` used rows with `< 12.5%` live density, zero pending dirty rows/fills,
/// and `Use::Idle` so `Atlas::reclaim_idle_pages` deterministically evicts page 0 on `rest()`.
fn prepare_sparse_idle_page0<S: 'static>(app: &mut TypedWindowApp<S>) {
    let placed = app
        .rt_mut()
        .text
        .icon_quad(&TALL_ICON, 600, [0.0, 0.0])
        .is_some();
    assert!(placed, "expected 600px icon to allocate on page 0");
    assert!(
        app.rt().text.atlas.page_used_rows(0) >= 512,
        "page 0 must reach PAGE0_RECLAIM_MIN_ROWS (got {})",
        app.rt().text.atlas.page_used_rows(0),
    );
    let _ = app.rt_mut().text.atlas.take_dirty_rect(0);
    let _ = app.rt_mut().text.atlas.take_fills();

    // Repaint only the small label so `last_active_live_texels` stays far below 12.5% of page 0.
    app.rt_mut().invalidate();
    render_until_settled(app);
    let _ = app.rt_mut().text.atlas.take_dirty_rect(0);
    let _ = app.rt_mut().text.atlas.take_fills();

    // Two empty frames transition page 0 from `ThisFrame -> LastFrame -> Idle`.
    app.rt_mut().text.begin_frame();
    app.rt_mut().text.begin_frame();
    assert!(!app.rt().needs_commit());
}

#[test]
fn visible_give_back_requests_redraw_when_rest_reclaims_sparse_page0() {
    let spec = AppSpec::new(
        "SparsePage0Rest",
        (400.0, 300.0),
        || (),
        |_, _| el().size(400.0, 300.0).child(text("hello world")),
    );
    let mut win = TypedWindowApp::from_app(App::new(spec), noop_waker());
    render_until_settled(&mut win);
    assert!(!win.rt().needs_commit());

    // Visible idle rest (`all == false`) with NO `on_rest` hook must still return `true` when
    // `rest()` reclaims sparse page 0 and marks the runtime dirty.
    prepare_sparse_idle_page0(&mut win);
    let resets_before = win.rt().text.atlas.resets();
    assert!(
        give_back_app(&mut win, false, false),
        "visible give_back_app must request redraw after sparse page-0 reclamation",
    );
    assert!(win.rt().text.atlas.resets() > resets_before);
    assert!(win.rt().needs_commit());

    // Settle again, then confirm visible `memory_warning_app` also propagates the dirty delta.
    render_until_settled(&mut win);
    prepare_sparse_idle_page0(&mut win);
    let resets_warn = win.rt().text.atlas.resets();
    assert!(
        memory_warning_app(&mut win, false, false),
        "visible memory_warning_app must request redraw after sparse page-0 reclamation",
    );
    assert!(win.rt().text.atlas.resets() > resets_warn);
    assert!(win.rt().needs_commit());

    // Unseen rest (`all == true`) reclaims sparse page 0 and marks `needs_commit`, but must NOT
    // request an immediate redraw while hidden.
    render_until_settled(&mut win);
    prepare_sparse_idle_page0(&mut win);
    let resets_unseen = win.rt().text.atlas.resets();
    assert!(
        !give_back_app(&mut win, true, false),
        "unseen give_back_app must not request an immediate redraw",
    );
    assert!(win.rt().text.atlas.resets() > resets_unseen);
    assert!(win.rt().needs_commit());
}

#[test]
fn mid_prepare_gpu_mask_eviction_invalidates_keep_cycles_and_recovers_next_frame() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let size = (480, 180);
    let target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("mid-prepare-eviction-test"),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());

    const SAMPLE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789 \
                          The quick brown fox jumps over the lazy dog while glyphs settle cleanly.";
    let mut rt = Runtime::new(
        (),
        |_, _| el().size(480.0, 180.0).child(text(SAMPLE)),
        (480.0, 180.0),
        Env::default(),
    );
    rt.core_mut().text.set_respect_user_font_smoothing(false);
    rt.core_mut()
        .text
        .set_font_smoothing(FontSmoothing::WindfoilChromium);
    // Pre-seed 5 outline rows so `outlines.rows() > OutlineStore::MIN_ROWS` on every platform font.
    rt.core_mut().text.atlas.outlines =
        OutlineStore::from_texels(vec![[0; 4]; (OUTLINE_WIDTH * 5) as usize]);
    renderer.attach_text(&mut rt.core_mut().text.atlas);

    // Frame 1: build glyph quads, upload outlines, and drain Windfoil GPU fills.
    rt.frame(0.0);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    draw_default_ui(
        &mut renderer,
        &gpu.device,
        &gpu.queue,
        &mut encoder,
        &view,
        rt.core_mut(),
        size,
        [0.0; 4],
    );
    renderer.submit(&gpu.queue, encoder);
    assert!(!rt.core().needs_commit());

    if cfg!(target_vendor = "apple")
        || renderer.core.uses_cpu_atlas_fills()
        || !renderer.core.allows_atlas_t2t_copy()
    {
        // Apple Silicon keeps CPU outline backing and software adapters fill Windfoil masks on CPU
        // instead of promoting `GpuMask`; still verify
        // `invalidate_rendered_text` advances `paint_count` and recovers on the next frame.
        let paint_before = rt.core().paint_count();
        rt.core_mut().invalidate_rendered_text();
        assert!(rt.core().needs_commit());
        assert!(rt.core().paint_count() > paint_before);
        rt.frame(0.0);
        assert!(!rt.core().needs_commit());
        assert!(
            rt.core()
                .instances
                .iter()
                .any(|inst| inst.kind() == Some(rune_paint::Kind::Glyph)),
        );
        return;
    }

    // Promote settled `Residency::Filled` entries on page 0 to `Residency::GpuMask`.
    let _ = rt.core_mut().text.rest();
    assert!(
        rt.core().text.atlas.has_gpu_masks_on_page(0),
        "expected settled Windfoil glyphs on page 0 to promote to GpuMask",
    );

    // Force an overlapping CPU row upload during `draw_default_ui` (`prepare_ui`), evicting the
    // settled `GpuMask` entries mid-prepare.
    let resets_before = rt.core().text.atlas.resets();
    let gen0_before = rt.core().text.atlas.page_gens()[0];
    let paint_before = rt.core().paint_count();
    let used_rows = rt.core().text.atlas.page_rows(0).max(1);
    rt.core_mut().text.atlas.ensure_page_rows(0, used_rows);
    rt.core_mut().text.atlas.resend_page(0);

    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    draw_default_ui(
        &mut renderer,
        &gpu.device,
        &gpu.queue,
        &mut encoder,
        &view,
        rt.core_mut(),
        size,
        [0.0; 4],
    );
    renderer.submit(&gpu.queue, encoder);

    assert!(
        rt.core().text.atlas.resets() > resets_before,
        "mid-prepare GpuMask eviction must advance atlas.resets()",
    );
    assert_ne!(
        rt.core().text.atlas.page_gens()[0],
        gen0_before,
        "mid-prepare GpuMask eviction must advance page 0 generation",
    );
    assert!(
        rt.core().needs_commit(),
        "mid-prepare eviction must mark runtime dirty for recovery frame",
    );
    assert!(
        rt.core().paint_count() > paint_before,
        "mid-prepare eviction must bump keep.cycles paint count via invalidate_rendered_text",
    );

    // Next recovery frame rebuilds fresh glyph quads and clears `needs_commit`.
    rt.frame(0.0);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    draw_default_ui(
        &mut renderer,
        &gpu.device,
        &gpu.queue,
        &mut encoder,
        &view,
        rt.core_mut(),
        size,
        [0.0; 4],
    );
    renderer.submit(&gpu.queue, encoder);
    assert!(!rt.core().needs_commit());
    assert!(rt.core().text.atlas.glyph_entries() > 0);
    assert!(
        rt.core()
            .instances
            .iter()
            .any(|inst| inst.kind() == Some(rune_paint::Kind::Glyph)),
        "recovery frame must emit fresh glyph instances",
    );
}

#[test]
fn retire_trim_unused_syncs_atlas_used_rows_and_clears_empty_page_epoch() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let gpu = Arc::new(gpu);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(
        (),
        |_, _| el().size(64.0, 32.0).child(text("trim")),
        (64.0, 32.0),
        Env::default(),
    );
    let mut retire = Retire::default();

    // Grow GPU page 0 to >= 1024 rows (`2048` rows -> >= 4x `ATLAS_START_ROWS` when emptied).
    assert!(
        rt.core_mut()
            .text
            .icon_quad(&TALL_ICON, 1024, [0.0, 0.0])
            .is_some(),
    );
    assert!(rt.core().text.atlas.page_rows(0) >= 1024);
    renderer.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut rt.core_mut().text.atlas,
        &[],
        (64, 32),
    );
    renderer.submit_uploads();
    assert!(renderer.core.atlas.height() >= 1024);
    assert!(
        renderer
            .core
            .uploads
            .atlas_used_rows
            .first()
            .copied()
            .unwrap_or(0)
            >= 1024,
    );
    assert_ne!(
        renderer.core.uploads.atlas_page_epochs.first().copied(),
        Some((0, 0)),
        "uploaded page 0 must record a non-zero (epoch, rev) state",
    );

    // Empty page 0 without running another `prepare_ui`, then run `Retire::trim_unused`.
    rt.core_mut().text.release_masks_keeping_backing();
    assert_eq!(rt.core().text.atlas.page_rows(0), 0);

    let _ = retire.trim_unused(&gpu, &mut renderer, rt.core_mut(), ResidencyDetail::Owners);
    assert_eq!(
        renderer.core.uploads.atlas_used_rows.first().copied(),
        Some(0),
        "Retire::trim_unused must sync atlas_used_rows before shrinking oversized pages",
    );

    if !cfg!(target_vendor = "apple")
        && renderer
            .core
            .atlas
            .usage()
            .contains(rune_gpu::TextureUsages::COPY_SRC)
    {
        assert_eq!(
            renderer.core.atlas.height(),
            ATLAS_START_ROWS,
            "non-Apple COPY_SRC trim_unused must shrink emptied >=4x page 0 back to ATLAS_START_ROWS",
        );
        assert_eq!(
            renderer.core.uploads.atlas_page_epochs.first().copied(),
            Some((0, 0)),
            "shrinking an empty page 0 must clear its recorded (epoch, rev) state to (0, 0)",
        );
    }
}

#[test]
fn delegating_empty_effect_registry_hash_only_wake_runs_prepare_ui_once() {
    use super::app::CompositorFrame;
    use super::render::{is_compositor_active, prepare_default_ui_for_upload};
    use crate::compose::{EffectRegistry, StatelessCompositor};
    use crate::pixels::ImageAtlas;

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let size = (240u32, 120u32);
    let target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("empty-effect-registry-hash-only-test"),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());

    let app_spec = App::new(AppSpec::new(
        "EmptyEffectRegistryHashWake",
        (240.0, 120.0),
        || (),
        |_, _| el().size(240.0, 120.0).child(text("hash-only wake")),
    ))
    .compositor(StatelessCompositor::new(EffectRegistry::new()));
    let mut app = TypedWindowApp::from_app(app_spec, noop_waker());
    assert!(app.has_compositor());
    assert!(
        !is_compositor_active(&app),
        "empty EffectRegistry must be treated as an inactive delegating compositor",
    );

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    render_until_settled(&mut app);

    // Frame 1: establish Baseline::Shadow and submit.
    {
        let rt = app.rt_mut();
        let proof = rt.upload_prefix_proof(false);
        let upload_paint = rt.upload_baseline_paint(false);
        rt.note_upload_prefix_submitted(upload_paint, proof, rt.instances.len());
        renderer.next_instances_with_prefix(upload_paint, None, proof, &rt.instances);
        let _ = prepare_default_ui_for_upload(&gpu, &mut renderer, rt, size, upload_paint);
    }
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let _ = app.render_compositor(CompositorFrame {
        device: &gpu.device,
        queue: &gpu.queue,
        encoder: &mut encoder,
        target: &view,
        format: OFFSCREEN_FORMAT,
        size,
        dt: 0.0,
        update_ms: 0.0,
        ui: &mut renderer,
    });
    app.rt_mut().frame.clear_default_ui_prepared();
    renderer.submit(&gpu.queue, encoder);
    assert!(renderer.core.last_instances().is_some());

    // Idle give-back demotes Baseline::Shadow -> Baseline::Hashes (`0 B` CPU shadow).
    let images = ImageAtlas::default();
    let _ = renderer.give_back(false, &mut app.rt_mut().text.atlas.resident_caches, &images);
    assert!(
        renderer.core.last_instances().is_none(),
        "visible give_back must demote Shadow to compact hash-only baseline",
    );

    // Frame 2 (hash-only wake redraw): `prepare_default_ui_for_upload` runs `prepare_ui` once,
    // stays in `Baseline::Hashes` (no shadow), latches `default_ui_prepared`, and the attached
    // empty `EffectRegistry` delegates to `draw_default_ui` without running a second `prepare_ui`.
    let prepares_before = renderer.core.uploads.prefix_stats.frames_total;
    let seq_before = renderer.core.prepare_seq();
    let upload_paint = {
        let rt = app.rt_mut();
        let proof = rt.upload_prefix_proof(false);
        let upload_paint = rt.upload_baseline_paint(false);
        rt.note_upload_prefix_submitted(upload_paint, proof, rt.instances.len());
        renderer.next_instances_with_prefix(upload_paint, None, proof, &rt.instances);
        let _ = prepare_default_ui_for_upload(&gpu, &mut renderer, rt, size, upload_paint);
        upload_paint
    };
    assert!(
        renderer
            .core
            .held_instances(upload_paint, app.rt().instances.len())
            .is_none(),
        "first identical wake redraw must stay on hash-only baseline without restoring Shadow",
    );
    assert!(
        app.rt().frame.default_ui_prepared(),
        "hash-only wake baseline must still latch default_ui_prepared for delegating compositors",
    );

    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let _ = app.render_compositor(CompositorFrame {
        device: &gpu.device,
        queue: &gpu.queue,
        encoder: &mut encoder,
        target: &view,
        format: OFFSCREEN_FORMAT,
        size,
        dt: 0.0,
        update_ms: 0.0,
        ui: &mut renderer,
    });
    app.rt_mut().frame.clear_default_ui_prepared();
    renderer.submit(&gpu.queue, encoder);

    assert_eq!(
        renderer.core.uploads.prefix_stats.frames_total - prepares_before,
        1,
        "empty EffectRegistry on hash-only wake must execute prepare_ui at most once",
    );
    assert_eq!(renderer.core.prepare_seq(), seq_before + 1);
    assert!(renderer.core.last_instances().is_none());
    assert!(!app.rt().frame.default_ui_prepared());
}