//! Cross-platform unit tests for web external image dimension validation/clamping, GPU upload
//! path selection, backing-texture size-change reallocation state machine, 2D canvas CPU fallback
//! draw planning, and `NativeSurface` wake signaling.

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use super::web as state;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
use super::web_state as state;

use super::{
    ByteFrame, ColorInfo, Format, GpuFrameContract, ImageFilter, NativeSurface, Orient, SurfaceFit,
    SurfacePlace, synthetic,
};
use state::{
    MAX_WEB_EXTERNAL_IMAGE_DIM, TextureAllocReason, TextureSlotAction, WebExternalImageKind,
    WebGpuUploadPath, WebTextureSlot, clamp_web_external_size, effective_web_max_dim,
    plan_cpu_draw, plan_gpu_upload_path, plan_texture_slot, validate_web_external_size,
    validate_web_gpu_size,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const ALL_KINDS: [WebExternalImageKind; 5] = [
    WebExternalImageKind::VideoFrame,
    WebExternalImageKind::ImageBitmap,
    WebExternalImageKind::HtmlCanvas,
    WebExternalImageKind::OffscreenCanvas,
    WebExternalImageKind::HtmlVideo,
];

#[test]
fn web_dimension_validation_enforces_nonzero_and_8192_cap() {
    assert_eq!(MAX_WEB_EXTERNAL_IMAGE_DIM, 8192);

    for ok in [[1, 1], [640, 360], [1920, 1080], [3840, 2160], [8192, 1], [1, 8192], [8192, 8192]] {
        assert_eq!(validate_web_external_size(ok), Ok(ok), "expected valid size {ok:?}");
    }

    for zero in [[0, 0], [0, 1], [1, 0], [0, 8192], [8192, 0]] {
        let err = validate_web_external_size(zero).unwrap_err();
        assert!(err.contains("non-zero"), "size={zero:?}: {err}");
    }

    for huge in [[8193, 1], [1, 8193], [8193, 8193], [16384, 16384], [u32::MAX, 16]] {
        let err = validate_web_external_size(huge).unwrap_err();
        assert!(err.contains("8192"), "size={huge:?}: {err}");
    }
}

#[test]
fn web_gpu_dimension_validation_and_clamping_honor_device_limits() {
    assert_eq!(effective_web_max_dim(0), 0);
    assert_eq!(effective_web_max_dim(2048), 2048);
    assert_eq!(effective_web_max_dim(4096), 4096);
    assert_eq!(effective_web_max_dim(8192), 8192);
    assert_eq!(effective_web_max_dim(16384), 8192);
    assert_eq!(effective_web_max_dim(u32::MAX), 8192);

    assert_eq!(validate_web_gpu_size([4096, 2048], 4096), Ok([4096, 2048]));
    assert!(validate_web_gpu_size([4097, 2048], 4096).unwrap_err().contains("4096"));
    assert!(validate_web_gpu_size([16, 16], 0).unwrap_err().contains("zero"));
    assert!(validate_web_gpu_size([8193, 16], 16384).unwrap_err().contains("8192"));

    assert_eq!(clamp_web_external_size([0, 100], 8192), None);
    assert_eq!(clamp_web_external_size([100, 0], 8192), None);
    assert_eq!(clamp_web_external_size([100, 100], 0), None);
    assert_eq!(clamp_web_external_size([1920, 1080], 4096), Some([1920, 1080]));
    assert_eq!(clamp_web_external_size([5000, 3000], 4096), Some([4096, 3000]));
    assert_eq!(clamp_web_external_size([12000, 10000], 16384), Some([8192, 8192]));
}

#[test]
fn web_external_image_kind_metadata_and_backend_upload_paths() {
    for kind in ALL_KINDS {
        assert!(!kind.name().is_empty());
        assert!(kind.supports_webgpu_copy());
        assert!(kind.supports_cpu_canvas_draw());
        for (flip_y, premultiplied_alpha) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            assert_eq!(
                plan_gpu_upload_path(kind, true, flip_y, premultiplied_alpha),
                WebGpuUploadPath::DirectCopy
            );
        }
    }

    // WebGL2 uploads unflipped/unpremultiplied ImageBitmap, HTMLCanvasElement, and
    // HTMLVideoElement directly, while VideoFrame, OffscreenCanvas, and flipped/premultiplied
    // ImageBitmap stage through a reusable 2D canvas to avoid wgpu downlevel rejections and
    // wgpu-hal/gles unimplemented/unreachable panics.
    assert_eq!(
        plan_gpu_upload_path(WebExternalImageKind::ImageBitmap, false, false, false),
        WebGpuUploadPath::DirectCopy
    );
    for (flip_y, premultiplied_alpha) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        assert_eq!(
            plan_gpu_upload_path(WebExternalImageKind::HtmlCanvas, false, flip_y, premultiplied_alpha),
            WebGpuUploadPath::DirectCopy
        );
        assert_eq!(
            plan_gpu_upload_path(WebExternalImageKind::HtmlVideo, false, flip_y, premultiplied_alpha),
            WebGpuUploadPath::DirectCopy
        );
        assert_eq!(
            plan_gpu_upload_path(WebExternalImageKind::VideoFrame, false, flip_y, premultiplied_alpha),
            WebGpuUploadPath::StageVia2dCanvas
        );
        assert_eq!(
            plan_gpu_upload_path(
                WebExternalImageKind::OffscreenCanvas,
                false,
                flip_y,
                premultiplied_alpha
            ),
            WebGpuUploadPath::StageVia2dCanvas
        );
    }

    assert!(WebExternalImageKind::VideoFrame.default_close_on_drop());
    assert!(WebExternalImageKind::VideoFrame.supports_close());
    assert!(!WebExternalImageKind::ImageBitmap.default_close_on_drop());
    assert!(WebExternalImageKind::ImageBitmap.supports_close());
    for non_closeable in [
        WebExternalImageKind::HtmlCanvas,
        WebExternalImageKind::OffscreenCanvas,
        WebExternalImageKind::HtmlVideo,
    ] {
        assert!(!non_closeable.default_close_on_drop());
        assert!(!non_closeable.supports_close());
    }

    assert!(GpuFrameContract::WEB.supported);
    assert!(GpuFrameContract::WEB.release_callback_on_skip);
    assert!(GpuFrameContract::WEB.oriented);
    assert!(!GpuFrameContract::WEB.producer_acquire_fence);
}

#[test]
fn webgl2_upload_planner_stages_flipped_or_premultiplied_image_bitmap() {
    assert_eq!(
        plan_gpu_upload_path(WebExternalImageKind::ImageBitmap, false, false, false),
        WebGpuUploadPath::DirectCopy
    );
    assert_eq!(
        plan_gpu_upload_path(WebExternalImageKind::ImageBitmap, false, true, false),
        WebGpuUploadPath::StageVia2dCanvas
    );
    assert_eq!(
        plan_gpu_upload_path(WebExternalImageKind::ImageBitmap, false, false, true),
        WebGpuUploadPath::StageVia2dCanvas
    );
    assert_eq!(
        plan_gpu_upload_path(WebExternalImageKind::ImageBitmap, false, true, true),
        WebGpuUploadPath::StageVia2dCanvas
    );
    for (flip_y, premultiplied_alpha) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        assert_eq!(
            plan_gpu_upload_path(
                WebExternalImageKind::ImageBitmap,
                true,
                flip_y,
                premultiplied_alpha
            ),
            WebGpuUploadPath::DirectCopy
        );
    }
}

#[test]
fn texture_slot_reallocation_state_machine_handles_resize_export_and_errors() {
    let mut slot = WebTextureSlot::new();
    assert_eq!(slot.current_size(), None);
    assert_eq!(slot.allocations(), 0);
    assert_eq!(slot.reuses(), 0);

    // 1. Initial frame allocates.
    let first = slot.transition([1280, 720], false, true, 8192).unwrap();
    assert_eq!(
        first,
        TextureSlotAction::Allocate {
            size: [1280, 720],
            reason: TextureAllocReason::Initial,
        }
    );
    assert_eq!(slot.current_size(), Some([1280, 720]));
    assert_eq!(slot.allocations(), 1);
    assert_eq!(slot.reuses(), 0);

    // 2. Consecutive frames of identical dimensions reuse the backing texture in place.
    for _ in 0..3 {
        let reuse = slot.transition([1280, 720], false, true, 8192).unwrap();
        assert_eq!(reuse, TextureSlotAction::Reuse { size: [1280, 720] });
    }
    assert_eq!(slot.allocations(), 1);
    assert_eq!(slot.reuses(), 3);

    // 3. Dimension change triggers a clean reallocation and updates tracked size.
    let resized = slot.transition([1920, 1080], false, true, 8192).unwrap();
    assert_eq!(
        resized,
        TextureSlotAction::Allocate {
            size: [1920, 1080],
            reason: TextureAllocReason::SizeChanged {
                from: [1280, 720],
                to: [1920, 1080],
            },
        }
    );
    assert_eq!(slot.current_size(), Some([1920, 1080]));
    assert_eq!(slot.allocations(), 2);

    // 4. Shrinking dimensions also reallocates cleanly.
    let shrunk = slot.transition([640, 360], false, true, 8192).unwrap();
    assert_eq!(
        shrunk,
        TextureSlotAction::Allocate {
            size: [640, 360],
            reason: TextureAllocReason::SizeChanged {
                from: [1920, 1080],
                to: [640, 360],
            },
        }
    );
    assert_eq!(slot.allocations(), 3);

    // 5. Exported snapshot prevents in-place overwrite even when dimensions match.
    let exported = slot.transition([640, 360], true, true, 8192).unwrap();
    assert_eq!(
        exported,
        TextureSlotAction::Allocate {
            size: [640, 360],
            reason: TextureAllocReason::ExportedSnapshot,
        }
    );
    assert_eq!(slot.allocations(), 4);

    // 6. Switching from a non-web-external source allocates fresh.
    let switched = slot.transition([640, 360], false, false, 8192).unwrap();
    assert_eq!(
        switched,
        TextureSlotAction::Allocate {
            size: [640, 360],
            reason: TextureAllocReason::SourceKindChanged,
        }
    );
    assert_eq!(slot.allocations(), 5);

    // 7. Invalid dimensions fail BEFORE mutating slot state or incrementing allocations.
    assert!(slot.transition([0, 360], false, true, 8192).is_err());
    assert!(slot.transition([4097, 360], false, true, 4096).is_err());
    assert!(slot.transition([8193, 360], false, true, 16384).is_err());
    assert_eq!(slot.current_size(), Some([640, 360]));
    assert_eq!(slot.allocations(), 5);

    // 8. Reset clears current size so the next frame allocates with Initial.
    slot.reset();
    assert_eq!(slot.current_size(), None);
    let after_reset = slot.transition([640, 360], false, true, 8192).unwrap();
    assert_eq!(
        after_reset,
        TextureSlotAction::Allocate {
            size: [640, 360],
            reason: TextureAllocReason::Initial,
        }
    );
    assert_eq!(slot.allocations(), 6);

    // Direct stateless helper agrees with invalid limit checks.
    assert!(plan_texture_slot(None, false, false, [8193, 1], 16384).is_err());
}

#[test]
fn cpu_canvas_draw_plan_handles_fit_fill_clip_orient_and_mirror() {
    let clip = [0.0, 0.0, 200.0, 200.0];
    let rect = [10.0, 20.0, 100.0, 100.0];

    // 200x100 fitted inside 100x100 letterboxes to 100x50 centred at (60, 70).
    let fit = plan_cpu_draw(
        [200, 100],
        rect,
        clip,
        SurfaceFit::Fit,
        SurfacePlace::CENTRED,
        0.75,
        ImageFilter::Nearest,
        Orient::UP,
        false,
    )
    .expect("valid fit plan");
    assert_eq!(fit.clip, [10.0, 20.0, 100.0, 100.0]);
    assert_eq!(fit.src_size, [200.0, 100.0]);
    assert!((fit.alpha - 0.75).abs() < 1e-6);
    assert!(!fit.smoothing);
    assert!((fit.transform[0] - 0.5).abs() < 1e-6);
    assert!((fit.transform[3] - 0.5).abs() < 1e-6);
    assert!((fit.transform[4] - 60.0).abs() < 1e-6);
    assert!((fit.transform[5] - 70.0).abs() < 1e-6);

    // 200x100 with Fill inside 100x100 scales to 200x100 (1:1) clipped to rect.
    let fill = plan_cpu_draw(
        [200, 100],
        rect,
        [20.0, 20.0, 80.0, 120.0],
        SurfaceFit::Fill,
        SurfacePlace::CENTRED,
        1.0,
        ImageFilter::Linear,
        Orient::UP,
        false,
    )
    .expect("valid fill plan");
    assert_eq!(fill.clip, [20.0, 20.0, 60.0, 100.0]);
    assert!(fill.smoothing);
    assert!((fill.transform[0] - 1.0).abs() < 1e-6);
    assert!((fill.transform[3] - 1.0).abs() < 1e-6);

    // ROTATE_90_CW maps buffer top-left (-sw/2, -sh/2) to upright top-right (+dw/2, -dh/2).
    let rot = plan_cpu_draw(
        [100, 50],
        [0.0, 0.0, 50.0, 100.0],
        clip,
        SurfaceFit::Stretch,
        SurfacePlace::CENTRED,
        1.0,
        ImageFilter::Linear,
        Orient::ROTATE_90_CW,
        false,
    )
    .expect("valid rotated plan");
    let [a, b, c, d, e, f] = rot.transform;
    let tl_x = a * (-50.0) + c * (-25.0) + e;
    let tl_y = b * (-50.0) + d * (-25.0) + f;
    assert!((tl_x - 50.0).abs() < 1e-4, "expected x=50, got {tl_x}");
    assert!(tl_y.abs() < 1e-4, "expected y=0, got {tl_y}");

    // Mirrored flips horizontal screen axis.
    let mir = plan_cpu_draw(
        [100, 50],
        [0.0, 0.0, 100.0, 50.0],
        clip,
        SurfaceFit::Stretch,
        SurfacePlace::CENTRED,
        1.0,
        ImageFilter::Linear,
        Orient::UP,
        true,
    )
    .expect("valid mirrored plan");
    assert!((mir.transform[0] + 1.0).abs() < 1e-6);

    // Degenerate inputs return None cleanly.
    assert!(plan_cpu_draw([0, 10], rect, clip, SurfaceFit::Fit, SurfacePlace::CENTRED, 1.0, ImageFilter::Linear, Orient::UP, false).is_none());
    assert!(plan_cpu_draw([10, 10], rect, clip, SurfaceFit::Fit, SurfacePlace::CENTRED, 0.0, ImageFilter::Linear, Orient::UP, false).is_none());
    assert!(plan_cpu_draw([10, 10], rect, [500.0, 500.0, 600.0, 600.0], SurfaceFit::Fit, SurfacePlace::CENTRED, 1.0, ImageFilter::Linear, Orient::UP, false).is_none());
    assert!(plan_cpu_draw([10, 10], [f32::NAN, 0.0, 10.0, 10.0], clip, SurfaceFit::Fit, SurfacePlace::CENTRED, 1.0, ImageFilter::Linear, Orient::UP, false).is_none());
    assert!(plan_cpu_draw([10, 10], rect, clip, SurfaceFit::Fit, SurfacePlace::CENTRED, 1.0, ImageFilter::Linear, Orient([2, 0, 0, 1]), false).is_none());
}

#[test]
fn native_surface_push_and_clear_wake_outside_lock_and_advance_revision() {
    let surface = NativeSurface::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let unlocked = Arc::new(AtomicBool::new(true));
    let w = wakes.clone();
    let u = unlocked.clone();
    let surface_ref = surface.clone();
    surface.set_waker(Arc::new(move || {
        // Reading revision inside the waker verifies the surface mutex was released first.
        let rev = surface_ref.revision();
        if rev == 0 {
            u.store(false, Ordering::SeqCst);
        }
        w.fetch_add(1, Ordering::SeqCst);
    }));

    let rev0 = surface.revision();
    surface.push_bytes(synthetic(16, 8, 1), 1).unwrap();
    let rev1 = surface.revision();
    assert!(rev1 > rev0);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Pushing a differently-sized frame wakes again and replaces the slot latest-wins.
    surface.push_bytes(synthetic(32, 16, 2), 2).unwrap();
    let rev2 = surface.revision();
    assert!(rev2 > rev1);
    assert_eq!(surface.latest().unwrap().size, [32, 16]);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    // Invalid push does not wake or mutate the latest frame.
    let bad = ByteFrame {
        width: 0,
        height: 8,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [Vec::new(), Vec::new()],
    };
    assert!(surface.push_bytes(bad, 3).is_err());
    assert_eq!(surface.revision(), rev2);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    // Clearing wakes and releases the latest frame.
    surface.clear();
    assert!(surface.latest().is_none());
    assert!(surface.revision() > rev2);
    assert_eq!(wakes.load(Ordering::SeqCst), 3);
    assert!(unlocked.load(Ordering::SeqCst));
}

#[test]
fn plan_cpu_draw_preserves_negative_invert_opacity_and_rejects_nan_clip() {
    let rect = [10.0, 20.0, 100.0, 100.0];
    let clip = [0.0, 0.0, 200.0, 200.0];

    // Negative opacity encodes the invert-colors sign bit; its magnitude is the draw alpha.
    for (opacity, expected_alpha) in [(-1.0_f32, 1.0_f64), (-0.5, 0.5), (-2.5, 1.0)] {
        let plan = plan_cpu_draw(
            [100, 100],
            rect,
            clip,
            SurfaceFit::Fit,
            SurfacePlace::CENTRED,
            opacity,
            ImageFilter::Linear,
            Orient::UP,
            false,
        )
        .expect("inverted-opacity draw must remain visible");
        assert!(
            (plan.alpha - expected_alpha).abs() < 1e-6,
            "opacity={opacity} alpha={} expected={expected_alpha}",
            plan.alpha
        );
    }

    // Zero (either sign) and non-finite opacity return None.
    for opacity in [0.0_f32, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(
            plan_cpu_draw(
                [100, 100],
                rect,
                clip,
                SurfaceFit::Fit,
                SurfacePlace::CENTRED,
                opacity,
                ImageFilter::Linear,
                Orient::UP,
                false,
            )
            .is_none(),
            "opacity={opacity} must be rejected"
        );
    }

    // Any non-finite clip bound returns None instead of being absorbed by `max`/`min`.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for idx in 0..4 {
            let mut bad_clip = clip;
            bad_clip[idx] = bad;
            assert!(
                plan_cpu_draw(
                    [100, 100],
                    rect,
                    bad_clip,
                    SurfaceFit::Fit,
                    SurfacePlace::CENTRED,
                    1.0,
                    ImageFilter::Linear,
                    Orient::UP,
                    false,
                )
                .is_none(),
                "clip[{idx}]={bad} must be rejected"
            );
        }
    }

    // Computing right/bottom edges in `f64` preserves small extents at large `f32` origins
    // where `rx + rw` would round back down to `rx` (2^30 has ULP 128 in `f32`).
    let origin = 1_073_741_824.0_f32;
    let extent = 32.0_f32;
    let wide = plan_cpu_draw(
        [32, 32],
        [origin, origin, extent, extent],
        [0.0, 0.0, 2_147_483_648.0_f32, 2_147_483_648.0_f32],
        SurfaceFit::Stretch,
        SurfacePlace::CENTRED,
        1.0,
        ImageFilter::Linear,
        Orient::UP,
        false,
    )
    .expect("f64 clip extent must preserve non-empty intersection");
    assert_eq!(wide.clip[2], 32.0);
    assert_eq!(wide.clip[3], 32.0);
}