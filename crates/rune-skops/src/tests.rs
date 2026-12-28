use std::collections::BTreeMap;

use crate::conformance::{
    ConformanceReport, DiffError, GmResult, RgbaBuffer, Tolerance, compare_png,
    compare_png_straight, compare_rgba, diff_heatmap, run_cpu_against_pngs,
};
use crate::gm::builtin_gms;
use crate::{
    ALL_OP_KINDS, BlendMode, BlurStyle, ClipOp, Color, ColorFilter, ColorMatrix, FillRule, Matrix,
    Paint, Path, PlaybackOptions, RRect, Recorder, SaveLayerRec, lower,
};

#[test]
fn save_restore_and_restore_to_count_track_depth() {
    let mut r = Recorder::new(64.0, 64.0);
    assert_eq!(r.save_count(), 1);
    let c1 = r.save();
    assert_eq!(c1, 1);
    assert_eq!(r.save_count(), 2);
    r.translate(20.0, 0.0);
    let _c2 = r.save();
    r.translate(20.0, 0.0);
    assert_eq!(r.save_count(), 3);
    r.restore_to_count(c1);
    assert_eq!(r.save_count(), 1);
    // Extra restore is a safe no-op.
    r.restore();
    assert_eq!(r.save_count(), 1);
    r.draw_rect([0.0, 0.0, 10.0, 10.0], Paint::fill(Color::srgb(0xff0000)));
    let pic = r.finish();
    let img = lower(&pic, &PlaybackOptions::new(64, 64)).render_cpu().unwrap();
    assert_eq!(img.pixel(5, 5), Some([255, 0, 0, 255]));
    assert_eq!(img.pixel(25, 5), Some([0, 0, 0, 0]));
}

#[test]
fn matrix_m44_projection_and_inverse() {
    let m = Matrix::from_m44_row_major([
        2.0, 0.0, 0.0, 10.0, //
        0.0, 3.0, 0.0, 20.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]);
    assert_eq!(m.map_point([4.0, 5.0]), Some([18.0, 35.0]));
    let inv = m.invert().unwrap();
    let back = inv.map_point([18.0, 35.0]).unwrap();
    assert!((back[0] - 4.0).abs() < 1e-4 && (back[1] - 5.0).abs() < 1e-4);
}

#[test]
fn clip_rect_and_clip_path_difference_punch_holes() {
    let mut r = Recorder::new(32.0, 32.0);
    r.clip_rect([4.0, 4.0, 28.0, 28.0], ClipOp::Intersect, true);
    r.clip_rect([12.0, 12.0, 20.0, 20.0], ClipOp::Difference, true);
    r.draw_color(Color::srgb(0x00ff00), BlendMode::Normal);
    let img = lower(&r.finish(), &PlaybackOptions::new(32, 32)).render_cpu().unwrap();
    assert_eq!(img.pixel(1, 1), Some([0, 0, 0, 0]));
    assert_eq!(img.pixel(8, 8), Some([0, 255, 0, 255]));
    assert_eq!(img.pixel(16, 16), Some([0, 0, 0, 0]));
}

#[test]
fn inverse_fill_rules_and_blur_styles_render_on_cpu() {
    let mut r = Recorder::new(40.0, 40.0);
    let sq = Path::new().polygon(vec![[10.0, 10.0], [30.0, 10.0], [30.0, 30.0], [10.0, 30.0]]);
    r.draw_path(sq, FillRule::InverseNonZero, Paint::fill(Color::srgb(0x0000ff)));
    let img = lower(&r.finish(), &PlaybackOptions::new(40, 40)).render_cpu().unwrap();
    assert_eq!(img.pixel(2, 2), Some([0, 0, 255, 255]));
    assert_eq!(img.pixel(20, 20), Some([0, 0, 0, 0]));

    let mut r2 = Recorder::new(48.0, 48.0);
    r2.draw_rect(
        [16.0, 16.0, 32.0, 32.0],
        Paint::fill(Color::srgb(0xff0000)).with_blur(BlurStyle::Outer, 2.5),
    );
    let img2 = lower(&r2.finish(), &PlaybackOptions::new(48, 48)).render_cpu().unwrap();
    assert_eq!(img2.pixel(24, 24).unwrap()[3], 0);
    assert!(img2.pixel(14, 24).unwrap()[3] > 10);
}

#[test]
fn save_layer_color_filter_and_rrect_normalization() {
    let rr = RRect::from_rect_xy([0.0, 0.0, 20.0, 10.0], 40.0, 40.0).normalized();
    assert!((rr.radii[0][0] - 5.0).abs() < 1e-4);

    let mut r = Recorder::new(32.0, 32.0);
    r.save_layer(
        SaveLayerRec::new(Some([4.0, 4.0, 28.0, 28.0]))
            .with_color_filter(ColorFilter::Matrix(ColorMatrix::invert(1.0))),
    );
    r.draw_rect([4.0, 4.0, 28.0, 28.0], Paint::fill(Color::srgb(0xff0000)));
    r.restore();
    let img = lower(&r.finish(), &PlaybackOptions::new(32, 32)).render_cpu().unwrap();
    assert_eq!(img.pixel(16, 16), Some([0, 255, 255, 255]));
}

#[test]
fn conformance_diff_metrics_png_round_trip_and_heatmap() {
    let mut a = RgbaBuffer::new(4, 4);
    for px in a.pixels.chunks_exact_mut(4) {
        px.copy_from_slice(&[100, 150, 200, 255]);
    }
    let mut b = a.clone();
    b.pixels[0] = 102; // within tol 2
    b.pixels[4] = 120; // outlier (delta 20)

    let m = compare_rgba(&a, &b, Tolerance::new(2, 0.1)).unwrap();
    assert!(m.passed);
    assert_eq!(m.differing_pixels, 2);
    assert_eq!(m.outlier_pixels, 1);
    assert_eq!(m.max_channel_delta, 20);
    assert_eq!(m.worst_pixel, Some((1, 0)));

    let strict = compare_rgba(&a, &b, Tolerance::EXACT).unwrap();
    assert!(!strict.passed);

    let png = a.encode_png().unwrap();
    assert!(compare_png(&png, &a, Tolerance::EXACT).unwrap().passed);
    assert!(compare_png_straight(&png, &a, Tolerance::EXACT).unwrap().passed);

    // Semi-transparent sRGB-premultiplied buffer round-trips without gamma distortion.
    let semi = RgbaBuffer::from_straight_rgba(1, 1, &[255, 89, 94, 128]).unwrap();
    let semi_png = semi.encode_png().unwrap();
    assert!(compare_png(&semi_png, &semi, Tolerance::new(1, 0.0)).unwrap().passed);

    let heat = diff_heatmap(&a, &b, 2).unwrap();
    assert_eq!(heat.pixel(1, 0).unwrap()[0], 255);

    let bad = RgbaBuffer::new(2, 2);
    assert!(matches!(compare_rgba(&a, &bad, Tolerance::EXACT), Err(DiffError::DimensionMismatch { .. })));
}

#[test]
fn all_builtin_gms_render_on_cpu_and_cover_every_op() {
    let scenes = builtin_gms();
    let mut goldens: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut results = Vec::with_capacity(scenes.len());
    for scene in &scenes {
        let pic = (scene.build)();
        let mut frame = lower(&pic, &PlaybackOptions::new(scene.width, scene.height));
        let img = frame
            .render_cpu()
            .unwrap_or_else(|e| panic!("GM `{}` failed on CPU: {e:?}", scene.name));
        assert!(img.non_zero_pixels() > 100, "GM `{}` rendered blank", scene.name);
        goldens.insert(scene.name.to_string(), img.encode_png().unwrap());
        let metrics = compare_rgba(&img, &img, Tolerance::EXACT).unwrap();
        results.push(GmResult {
            name: scene.name,
            metrics,
            op_counts: frame.op_counts,
            cpu_record_ms: None,
            gpu_ms: None,
        });
    }
    let report = ConformanceReport::from_results(results);
    assert_eq!(report.uncovered_ops(), Vec::<&str>::new(), "every CanvasOp must be covered");
    assert_eq!(report.coverage.len(), ALL_OP_KINDS.len());
    assert!(report.to_markdown_table().contains("| `drawTextBlob` |"));

    let png_report = run_cpu_against_pngs(&scenes, |name| {
        goldens.get(name).cloned().ok_or_else(|| format!("missing golden {name}"))
    })
    .unwrap();
    assert!(png_report.all_passed());
}
