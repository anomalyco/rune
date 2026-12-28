#![cfg(all(feature = "gpu", not(target_arch = "wasm32")))]

use rune_skops::conformance::{RgbaBuffer, compare_rgba, run_cpu_vs_gpu};
use rune_skops::{GpuPlayer, PlaybackOptions, builtin_gms, lower};

#[test]
fn builtin_gms_match_between_cpu_and_gpu() {
    let Some(mut gpu) = GpuPlayer::test_new() else {
        return;
    };
    let info = gpu.adapter_info();
    eprintln!("rune-skops GPU conformance adapter: {} ({:?})", info.name, info.backend);

    let scenes = builtin_gms();
    let report = run_cpu_vs_gpu(&scenes, &mut gpu).expect("run CPU vs GPU GM suite");
    eprintln!("{}", report.to_markdown_table());

    assert!(
        report.uncovered_ops().is_empty(),
        "uncovered ops: {:?}",
        report.uncovered_ops()
    );
    let failed: Vec<_> = report
        .results
        .iter()
        .filter(|r| !r.metrics.passed)
        .map(|r| (r.name, r.metrics))
        .collect();
    assert!(failed.is_empty(), "GM scenes exceeded tolerance: {failed:#?}");
}

#[test]
fn gpu_render_reports_timing_and_matches_repeat_playback() {
    let Some(mut gpu) = GpuPlayer::test_new() else {
        return;
    };
    let scene = builtin_gms()
        .into_iter()
        .find(|s| s.name == "images_and_nine_patch")
        .expect("images_and_nine_patch GM");
    let pic = (scene.build)();
    let mut frame = lower(&pic, &PlaybackOptions::new(scene.width, scene.height));
    let cpu_img: RgbaBuffer = frame.render_cpu().expect("CPU render");
    let first = gpu.render(&mut frame);
    let second = gpu.render(&mut frame);
    assert!(first.report.cpu_record_ms.is_finite() && first.report.cpu_record_ms >= 0.0);
    assert!(compare_rgba(&cpu_img, &first.image, scene.tolerance).expect("compare").passed);
    assert!(compare_rgba(&first.image, &second.image, scene.tolerance).expect("repeat").passed);
}
