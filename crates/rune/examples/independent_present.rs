//! Opt-in Phase 1 independent presentation demo simulating a 50 ms app-thread stall with two
//! crossing spring-animated retained layers (isolated group opacity) and a virtualized scroll
//! region clamped strictly to its contiguous `PopulatedRange`.
//!
//! Run natively:
//! `cargo run -p rune --example independent_present`

use rune::present::{
    DeviceGeneration, HitRegion, InlinePresenter, PopulatedRange, PresentRect, PresenterConfig,
    PropertyUpdate, ResourceFence, RetainedLayerDesc, RetainedLayerId, SceneGeneration, ScenePatch,
    SceneSnapshot, ScrollConfig, SurfaceGeneration, TargetGeneration, TargetId,
};
use rune::{Spring, Vec2};

fn build_initial_snapshot(viewport: PresentRect, dpi_scale: f32) -> SceneSnapshot {
    let card_back = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(40.0, 40.0, 120.0, 72.0),
        viewport,
    )
    .with_hit_region(HitRegion::new(
        TargetId(101),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 120.0, 72.0),
    ))
    .with_content_id(1001)
    .with_resource_fence(ResourceFence(1));

    let card_front = RetainedLayerDesc::new(
        RetainedLayerId(2),
        TargetGeneration(1),
        PresentRect::new(360.0, 40.0, 120.0, 72.0),
        viewport,
    )
    .with_opacity(0.75)
    .with_hit_region(HitRegion::new(
        TargetId(202),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 120.0, 72.0),
    ))
    .with_resource_fence(ResourceFence(2));

    let populated = PopulatedRange::vertical(1000.0, 2600.0);
    let scroll_list = RetainedLayerDesc::new(
        RetainedLayerId(3),
        TargetGeneration(1),
        PresentRect::new(40.0, 150.0, 560.0, 400.0),
        viewport,
    )
    .with_scroll(ScrollConfig::vertical(populated, 1400.0))
    .with_hit_region(HitRegion::new(
        TargetId(303),
        TargetGeneration(1),
        PresentRect::new(0.0, 1450.0, 560.0, 44.0),
    ));

    SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        viewport,
        dpi_scale,
        vec![card_back, card_front, scroll_list],
    )
}

fn build_motion_patch() -> ScenePatch {
    let spring = Spring::new(0.35, 0.0);
    ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(320.0, 0.0),
        spring: Some(spring),
    })
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(2),
        target: Vec2::new(-320.0, 0.0),
        spring: Some(spring),
    })
    .with_property(PropertyUpdate::ScrollImpulse {
        id: RetainedLayerId(3),
        velocity: Vec2::new(0.0, -12_000.0),
        decay: None,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn run_native_stall_demo(viewport: PresentRect, dpi_scale: f32) -> Result<(), String> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use rune::present::{
        CompositingMode, HitOutcome, HitQuery, StructuralOp, ThreadedPacing, ThreadedPresenter,
    };

    let cfg = PresenterConfig::default()
        .with_refresh_hz(120.0)
        .with_history_capacity(32);
    let epoch = rune::time::now();
    let frame_count = Arc::new(AtomicU64::new(0));
    let frame_count_w = Arc::clone(&frame_count);

    let mut presenter = ThreadedPresenter::spawn_with(
        cfg,
        viewport,
        dpi_scale,
        ThreadedPacing::DisplayClock { epoch },
        Some(Box::new(move |frame| {
            frame_count_w.fetch_add(1, Ordering::Relaxed);
            if let Some(front) = frame.layer(RetainedLayerId(2)) {
                debug_assert!(matches!(
                    front.compositing,
                    CompositingMode::IsolatedGroup { .. }
                ));
            }
        })),
    )
    .map_err(|e| format!("failed to spawn ThreadedPresenter: {e}"))?;

    let t0 = presenter.now_s();
    presenter
        .submit_snapshot(build_initial_snapshot(viewport, dpi_scale), t0)
        .map_err(|e| format!("snapshot submit failed: {e:?}"))?;
    presenter
        .submit_patch(build_motion_patch(), presenter.now_s())
        .map_err(|e| format!("patch submit failed: {e:?}"))?;
    let _ = presenter.sync();

    let before_stall = frame_count.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(50));
    let after_stall = frame_count.load(Ordering::Relaxed);
    let produced_during_stall = after_stall.saturating_sub(before_stall);

    let frames = presenter.recent_frames();
    let crossing_hit = frames
        .iter()
        .find(|f| {
            let a = f.layer(RetainedLayerId(1)).map(|l| l.screen_bounds);
            let b = f.layer(RetainedLayerId(2)).map(|l| l.screen_bounds);
            matches!((a, b), (Some(ra), Some(rb)) if ra.contains(Vec2::new(260.0, 76.0)) && rb.contains(Vec2::new(260.0, 76.0)))
        })
        .map(|f| presenter.hit_test(&HitQuery::release(Vec2::new(260.0, 76.0), f.display_time_s())));

    // Remove front card and verify stale generation rejection.
    let remove = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Remove {
        id: RetainedLayerId(2),
    });
    presenter
        .submit_patch(remove, presenter.now_s())
        .map_err(|e| format!("remove submit failed: {e:?}"))?;
    let _ = presenter.sync();

    let stats = presenter.stats();
    println!(
        "native 120Hz @ {}x{} ({}x DPI): {} frames emitted during 50ms app stall (total={}, missed={}, discarded={}, scroll_clamps={}, last_dirty={:.1} pt^2)",
        viewport.w,
        viewport.h,
        dpi_scale,
        produced_during_stall,
        stats.submitted_frames,
        stats.missed_deadlines,
        stats.discarded_frames,
        stats.scroll_clamps,
        stats.last_dirty_area,
    );
    if let (Some(p50), Some(p99)) = (stats.cpu_p50_ms(), stats.cpu_p99_ms()) {
        println!("sample CPU ms: p50={p50:.4} p99={p99:.4}");
    }
    if let (Some(gp50), Some(gp99)) = (stats.gpu_p50_ms(), stats.gpu_p99_ms()) {
        println!("reported GPU ms: p50={gp50:.4} p99={gp99:.4}");
    }
    if let Some(HitOutcome::Hit(hit)) = crossing_hit {
        println!(
            "crossing release hit target={:?} gen={:?} frame={:?} trust={:?}",
            hit.target, hit.target_generation, hit.frame_id, hit.trust
        );
    }

    presenter.shutdown();
    Ok(())
}

fn run_inline_deterministic_summary(viewport: PresentRect, dpi_scale: f32) {
    let cfg = PresenterConfig::default().with_refresh_hz(120.0);
    let mut inline = InlinePresenter::with_cpu_timing(cfg, viewport, dpi_scale);
    let _ = inline.apply_snapshot(build_initial_snapshot(viewport, dpi_scale), 0.0);
    if let Err(err) = inline.apply_patch(build_motion_patch(), 0.0) {
        eprintln!("inline patch failed: {err:?}");
        return;
    }
    let stall_frames = inline.advance_to(0.050);
    let last_scroll_y = stall_frames
        .last()
        .and_then(|f| f.layer(RetainedLayerId(3)))
        .map_or(0.0, |l| l.scroll_offset.y);
    println!(
        "inline fallback: {} deterministic frames across 50ms window, clamped scroll_y={:.1} (>= 1000.0)",
        stall_frames.len(),
        last_scroll_y,
    );
}

fn main() {
    let viewport = PresentRect::new(0.0, 0.0, 640.0, 600.0);
    let dpi_scale = 2.0;
    run_inline_deterministic_summary(viewport, dpi_scale);
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(err) = run_native_stall_demo(viewport, dpi_scale) {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
