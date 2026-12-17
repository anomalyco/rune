#![forbid(unsafe_code)]

use super::{
    Glass, GlassCapacityError, GlassLight, INITIAL_GLASS, INITIAL_GLIGHTS, MAX_SHADER_COUNT, max_storage_items,
    next_storage_capacity, plan_capacities, pyramid_mip_dims,
};
use crate::Prim;

fn limits_with_buffers(max_buffer_size: u64, max_storage_buffer_binding_size: u64) -> rune_gpu::Limits {
    let mut limits = rune_gpu::Limits::default();
    #[allow(clippy::field_reassign_with_default)]
    {
        limits.max_buffer_size = max_buffer_size;
        limits.max_storage_buffer_binding_size = max_storage_buffer_binding_size;
    }
    limits
}

#[test]
fn max_storage_items_respects_buffer_binding_and_f32_exact_count() {
    let glass_stride = std::mem::size_of::<Glass>();
    let light_stride = std::mem::size_of::<GlassLight>();

    // Default limits: 256 MiB buffer, 128 MiB storage binding.
    let def = rune_gpu::Limits::default();
    assert_eq!(max_storage_items(&def, glass_stride), (128 << 20) / glass_stride);
    assert_eq!(max_storage_items(&def, light_stride), (128 << 20) / light_stride);

    // Smaller of max_buffer_size and max_storage_buffer_binding_size governs.
    let tight_buf = limits_with_buffers(960, 4096);
    assert_eq!(max_storage_items(&tight_buf, glass_stride), 10);
    let tight_bind = limits_with_buffers(4096, 1000);
    assert_eq!(max_storage_items(&tight_bind, glass_stride), 10);
    assert_eq!(max_storage_items(&tight_bind, light_stride), 31);

    // Zero and sub-item ceilings yield 0; zero stride yields 0.
    assert_eq!(max_storage_items(&limits_with_buffers(0, 0), glass_stride), 0);
    assert_eq!(max_storage_items(&limits_with_buffers(95, 95), glass_stride), 0);
    assert_eq!(max_storage_items(&def, 0), 0);

    // Huge GPU limits are clamped to the exact IEEE-754 f32 consecutive integer bound (2^24).
    let huge = limits_with_buffers(u64::MAX, u64::MAX);
    assert_eq!(max_storage_items(&huge, glass_stride), MAX_SHADER_COUNT);
    assert_eq!(max_storage_items(&huge, light_stride), MAX_SHADER_COUNT);
    assert_eq!((MAX_SHADER_COUNT as f32) as usize, MAX_SHADER_COUNT);
    assert_ne!(((MAX_SHADER_COUNT + 1) as f32) as usize, MAX_SHADER_COUNT + 1);
}

#[test]
fn next_storage_capacity_grows_past_initial_bounds_and_clamps_to_max() {
    // Steady path never reallocates.
    assert_eq!(next_storage_capacity(INITIAL_GLASS, 0, 1024), Some(8));
    assert_eq!(next_storage_capacity(INITIAL_GLASS, 8, 1024), Some(8));
    assert_eq!(next_storage_capacity(INITIAL_GLIGHTS, 32, 1024), Some(32));

    // Power-of-two growth past the old 8-slab and 32-light fixed limits.
    assert_eq!(next_storage_capacity(INITIAL_GLASS, 9, 1024), Some(16));
    assert_eq!(next_storage_capacity(16, 16, 1024), Some(16));
    assert_eq!(next_storage_capacity(16, 17, 1024), Some(32));
    assert_eq!(next_storage_capacity(INITIAL_GLIGHTS, 33, 1024), Some(64));
    assert_eq!(next_storage_capacity(64, 65, 1024), Some(128));

    // Power-of-two overshoot is clamped to max_cap rather than failing when needed <= max_cap.
    assert_eq!(next_storage_capacity(8, 9, 10), Some(10));
    assert_eq!(next_storage_capacity(10, 10, 10), Some(10));
    assert_eq!(next_storage_capacity(10, 11, 10), None);
    assert_eq!(next_storage_capacity(8, MAX_SHADER_COUNT, MAX_SHADER_COUNT), Some(MAX_SHADER_COUNT));
    assert_eq!(next_storage_capacity(8, usize::MAX, MAX_SHADER_COUNT), None);

    // Zero ceiling still permits empty slices and rejects non-empty ones.
    assert_eq!(next_storage_capacity(0, 0, 0), Some(0));
    assert_eq!(next_storage_capacity(0, 1, 0), None);
}

#[test]
fn plan_capacities_validates_both_buffers_atomically_and_formats_error() {
    assert_eq!(plan_capacities(8, 12, 64, 32, 40, 128), Ok((16, 64)));
    assert_eq!(plan_capacities(16, 4, 64, 64, 10, 128), Ok((16, 64)));

    // Glass overflows.
    let err = plan_capacities(8, 65, 64, 32, 10, 128).unwrap_err();
    assert_eq!(err, GlassCapacityError { glass: 65, max_glass: 64, lights: 10, max_lights: 128 });
    assert_eq!(err.to_string(), "glass render input exceeds capacity: 65 slabs (max 64), 10 lights (max 128)");

    // Lights overflow even when glass would have grown: returns Err with exact counts.
    let err = plan_capacities(8, 20, 64, 32, 129, 128).unwrap_err();
    assert_eq!(err, GlassCapacityError { glass: 20, max_glass: 64, lights: 129, max_lights: 128 });
    let _: &dyn std::error::Error = &err;
}

/// Interpolated `in.uv` emitted by `vs_down` at destination pixel centre `(ix + 0.5, iy + 0.5)`.
fn fullscreen_uv(ix: u32, iy: u32, dst_w: u32, dst_h: u32) -> (f64, f64) {
    // Clip-space triangle vertices for vi = 0, 1, 2:
    // p0 = (0, 0) -> clip (-1, -1), uv (0, 1)
    // p1 = (2, 0) -> clip ( 3, -1), uv (2, 1)
    // p2 = (0, 2) -> clip (-1,  3), uv (0, -1)
    let ndc_x = 2.0 * (f64::from(ix) + 0.5) / f64::from(dst_w) - 1.0;
    let ndc_y = 1.0 - 2.0 * (f64::from(iy) + 0.5) / f64::from(dst_h);
    let w1 = (ndc_x + 1.0) / 4.0;
    let w2 = (ndc_y + 1.0) / 4.0;
    let w0 = 1.0 - w1 - w2;
    let u = w0 * 0.0 + w1 * 2.0 + w2 * 0.0;
    let v = w0 * 1.0 + w1 * 1.0 - w2;
    (u, v)
}

#[test]
fn fs_down_uv_matches_legacy_on_even_transitions_and_stays_symmetric_on_odd_mips() {
    for &(w, h) in &[(1, 1), (64, 64), (96, 80), (101, 77), (127, 95), (1280, 720), (1920, 1080)] {
        let dims = pyramid_mip_dims(w, h);
        let mut src = (w, h);
        for (level, &(dw, dh)) in dims.iter().enumerate() {
            // Mirror symmetry and strict (0, 1) bounds (no overshoot on div_ceil(2) mip 0).
            for ix in [0, dw / 2, dw - 1] {
                let (u, _) = fullscreen_uv(ix, 0, dw, dh);
                let (u_mir, _) = fullscreen_uv(dw - 1 - ix, 0, dw, dh);
                assert!(u > 0.0 && u < 1.0, "{w}x{h} mip {level} ({dw}x{dh}) ix={ix}: u={u}");
                assert!((u + u_mir - 1.0).abs() < 1e-12, "{w}x{h} mip {level} x mirror: {u} + {u_mir}");
                if src.0 == dw * 2 {
                    let legacy = (f64::from(ix) + 0.5) * 2.0 / f64::from(src.0);
                    assert!((u - legacy).abs() < 1e-12, "{w}x{h} mip {level} even-x parity");
                }
            }
            for iy in [0, dh / 2, dh - 1] {
                let (_, v) = fullscreen_uv(0, iy, dw, dh);
                let (_, v_mir) = fullscreen_uv(0, dh - 1 - iy, dw, dh);
                assert!(v > 0.0 && v < 1.0, "{w}x{h} mip {level} ({dw}x{dh}) iy={iy}: v={v}");
                assert!((v + v_mir - 1.0).abs() < 1e-12, "{w}x{h} mip {level} y mirror: {v} + {v_mir}");
                if src.1 == dh * 2 {
                    let legacy = (f64::from(iy) + 0.5) * 2.0 / f64::from(src.1);
                    assert!((v - legacy).abs() < 1e-12, "{w}x{h} mip {level} even-y parity");
                }
            }
            if dw % 2 == 1 {
                let (uc, _) = fullscreen_uv(dw / 2, 0, dw, dh);
                assert!((uc - 0.5).abs() < 1e-12, "{w}x{h} mip {level} odd-w center: {uc}");
            }
            if dh % 2 == 1 {
                let (_, vc) = fullscreen_uv(0, dh / 2, dw, dh);
                assert!((vc - 0.5).abs() < 1e-12, "{w}x{h} mip {level} odd-h center: {vc}");
            }
            src = (dw, dh);
        }
    }
}

#[test]
fn pyramid_mip_dims_match_odd_and_16_9_chains() {
    assert_eq!(pyramid_mip_dims(101, 77), vec![(51, 39), (25, 19), (12, 9), (6, 4), (3, 2), (1, 1)]);
    assert_eq!(pyramid_mip_dims(127, 95), vec![(64, 48), (32, 24), (16, 12), (8, 6), (4, 3), (2, 1), (1, 1)]);
    assert_eq!(
        pyramid_mip_dims(1280, 720),
        vec![(640, 360), (320, 180), (160, 90), (80, 45), (40, 22), (20, 11), (10, 5)]
    );
}

#[test]
fn glass_light_from_emitter_clamps_negative_area_and_rejects_non_finite() {
    let neg_area = Prim::rect(10.0, 20.0, -4.0, 9.0).emissive([1.0, 0.5, 0.25]);
    let gl = GlassLight::from_emitter(&neg_area, 12.0, 2.0).unwrap();
    assert_eq!(gl.pos, [8.0, 24.5, 12.0, 0.0]);
    assert_eq!(gl.color, [2.0, 1.0, 0.5, 0.0]);

    let huge = Prim::rect(0.0, 0.0, f32::MAX, f32::MAX).emissive([1.0, 0.0, 0.0]);
    let gl_huge = GlassLight::from_emitter(&huge, 0.0, 1.0).unwrap();
    assert!(gl_huge.pos.iter().all(|v| v.is_finite()));
    assert!(gl_huge.pos[3] > 0.0);

    let ok = Prim::rect(0.0, 0.0, 16.0, 9.0).emissive([1.0, 0.5, 0.25]);
    assert_eq!(GlassLight::from_emitter(&ok, 4.0, 1.0).unwrap().pos[3], 6.0);
    assert!(GlassLight::from_emitter(&ok, f32::NAN, 1.0).is_none());
    assert!(GlassLight::from_emitter(&ok, 4.0, f32::INFINITY).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(f32::NAN, 0.0, 4.0, 4.0).emissive([1.0; 3]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(0.0, 0.0, f32::INFINITY, 4.0).emissive([1.0; 3]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(0.0, 0.0, 4.0, 4.0).emissive([f32::INFINITY, 0.0, 0.0]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(0.0, 0.0, 4.0, 4.0).emissive([1.0, f32::NAN, 0.0]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(f32::MAX, 0.0, f32::MAX, 1.0).emissive([1.0; 3]), 0.0, 1.0).is_none());
    assert!(GlassLight::from_emitter(&Prim::rect(0.0, 0.0, 4.0, 4.0).emissive([f32::MAX, 0.0, 0.0]), 0.0, 2.0).is_none());
}
