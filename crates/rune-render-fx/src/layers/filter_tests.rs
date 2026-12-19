//! Unit tests for `layers::filter` sampler selection, mip-level counts, planner pool separation,
//! rotation-to-affine conversion, and filtered WGSL invariants.

use std::f32::consts::FRAC_PI_2;

use super::{
    FILTERED_WGSL, filtered_source, mip_sampler_anisotropy, mip_sampler_descriptor,
    rotate_to_affine,
};
use crate::layers::cutout::InlineCutout;
use crate::layers::plan::{Describe, Disposition, Held, Kept, Layer, Move, Planned, Planner, Pools};
use crate::{Blend, BlendMode, LayerFilter, NO_CLIP, layer_mip_level_count, mip_chain_bytes};

#[derive(Clone, Copy)]
struct TestHeld(Held);

impl Describe for TestHeld {
    fn held(&self) -> Held {
        self.0
    }
}

fn test_layer(w: f32, h: f32, filter: LayerFilter, mips: bool, cache: Option<(u64, u64)>) -> Layer {
    let rect = [0.0, 0.0, w, h];
    Layer {
        begin: 0,
        end: 2,
        parent: None,
        edges: rect,
        vis: rect,
        clip: NO_CLIP,
        limit: rect,
        fade: [0; 4],
        opacity: 0.5,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false,
        filter,
        mips,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: rect,
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None,
    }
}

#[test]
fn mip_sampler_selection_matches_backend_anisotropy_guarantees() {
    for backend in [
        rune_gpu::Backend::Metal,
        rune_gpu::Backend::Dx12,
        rune_gpu::Backend::BrowserWebGpu,
    ] {
        assert_eq!(mip_sampler_anisotropy(backend), 16, "{backend:?}");
        let desc = mip_sampler_descriptor(backend);
        assert_eq!(desc.mag_filter, rune_gpu::FilterMode::Linear);
        assert_eq!(desc.min_filter, rune_gpu::FilterMode::Linear);
        assert_eq!(desc.mipmap_filter, rune_gpu::MipmapFilterMode::Linear);
        assert_eq!(desc.address_mode_u, rune_gpu::AddressMode::ClampToEdge);
        assert_eq!(desc.address_mode_v, rune_gpu::AddressMode::ClampToEdge);
        assert_eq!(desc.address_mode_w, rune_gpu::AddressMode::ClampToEdge);
        assert_eq!(desc.anisotropy_clamp, 16);
    }
    for backend in [
        rune_gpu::Backend::Vulkan,
        rune_gpu::Backend::Gl,
        rune_gpu::Backend::Noop,
    ] {
        assert_eq!(mip_sampler_anisotropy(backend), 1, "{backend:?}");
        let desc = mip_sampler_descriptor(backend);
        assert_eq!(desc.mag_filter, rune_gpu::FilterMode::Linear);
        assert_eq!(desc.min_filter, rune_gpu::FilterMode::Linear);
        assert_eq!(desc.mipmap_filter, rune_gpu::MipmapFilterMode::Linear);
        assert_eq!(desc.anisotropy_clamp, 1);
    }
}

#[test]
fn uses_filtered_composite_routes_only_non_default_standard_layers() {
    assert!(!test_layer(64.0, 64.0, LayerFilter::Linear, false, None).uses_filtered_composite());
    assert!(test_layer(64.0, 64.0, LayerFilter::Nearest, false, None).uses_filtered_composite());
    assert!(test_layer(64.0, 64.0, LayerFilter::Sharp, false, None).uses_filtered_composite());
    assert!(test_layer(64.0, 64.0, LayerFilter::Linear, true, None).uses_filtered_composite());

    let mut masked = test_layer(64.0, 64.0, LayerFilter::Nearest, true, None);
    masked.mask = Some(0);
    assert!(!masked.uses_filtered_composite());

    let mut shadowed = test_layer(64.0, 64.0, LayerFilter::Sharp, false, None);
    shadowed.drop_shadow = Some(0);
    assert!(!shadowed.uses_filtered_composite());

    let mut blurred = test_layer(64.0, 64.0, LayerFilter::Nearest, false, None);
    blurred.motion_blur = Some(0);
    assert!(!blurred.uses_filtered_composite());
}

#[test]
fn planner_separates_mipped_and_unmipped_spares_and_retained_caches() {
    let mut planner = Planner::default();
    let plain_spare = [TestHeld(Held {
        size: [64, 64],
        bytes: 64 * 64 * 4,
        cache: None,
        last_used: 1,
        content: [0.0; 2],
        mipped: false,
    })];
    let slots: [Option<TestHeld>; 1] = [None];
    let mipped_layer = [test_layer(64.0, 64.0, LayerFilter::Linear, true, None)];
    planner.decide(
        &mipped_layer,
        &Pools { slots: &slots, retained: &[], spare: &plain_spare, bpp: 4 },
        1024 * 1024,
        true,
        4096,
        4096,
    );
    assert!(
        planner.moves.contains(&Move::Create { slot: 0, size: [64, 64] }),
        "mipped layer must not claim unmipped spare: {:?}",
        planner.moves
    );

    let levels = layer_mip_level_count(64, 64);
    assert_eq!(levels, 7);
    let mipped_bytes = mip_chain_bytes(64, 64, levels, 1, 4);
    assert!(mipped_bytes > 64 * 64 * 4);
    let mipped_spare = [TestHeld(Held {
        size: [64, 64],
        bytes: mipped_bytes,
        cache: None,
        last_used: 1,
        content: [0.0; 2],
        mipped: true,
    })];
    planner.decide(
        &mipped_layer,
        &Pools { slots: &slots, retained: &[], spare: &mipped_spare, bpp: 4 },
        1024 * 1024,
        true,
        4096,
        4096,
    );
    assert!(
        planner.moves.contains(&Move::Set { slot: 0, from: Kept::Spare(0) }),
        "mipped layer reuses matching mipped spare: {:?}",
        planner.moves
    );

    // An unmipped retained cache must miss when the layer turns on mips (even with the same key).
    let retained_plain = [TestHeld(Held {
        size: [64, 64],
        bytes: 64 * 64 * 4,
        cache: Some((7, 99)),
        last_used: 1,
        content: [64.0, 64.0],
        mipped: false,
    })];
    let cached_mipped = [test_layer(64.0, 64.0, LayerFilter::Linear, true, Some((7, 99)))];
    planner.decide(
        &cached_mipped,
        &Pools { slots: &slots, retained: &retained_plain, spare: &[], bpp: 4 },
        1024 * 1024,
        true,
        4096,
        4096,
    );
    assert!(matches!(planner.dispositions[0], Disposition::Render { .. }));
    assert!(planner.moves.contains(&Move::Create { slot: 0, size: [64, 64] }));
}

#[test]
fn rotate_to_affine_matches_quarter_turn_about_pivot() {
    let [a, b, c, d, tx, ty] = rotate_to_affine(FRAC_PI_2, [10.0, 20.0]);
    let (x, y) = (15.0_f32, 20.0_f32);
    let sx = a * x + b * y + tx;
    let sy = c * x + d * y + ty;
    assert!((sx - 10.0).abs() < 1e-5, "sx={sx}");
    assert!((sy - 25.0).abs() < 1e-5, "sy={sy}");
}

#[test]
fn filtered_wgsl_preserves_uniform_derivatives_and_avoids_reserved_filter_ident() {
    let src = filtered_source();
    assert!(src.contains("clip_alpha_stops"));
    assert!(FILTERED_WGSL.contains("textureSampleGrad"));
    assert!(!FILTERED_WGSL.contains("let filter ="));
    let dpdx_pos = FILTERED_WGSL.find("dpdx(p)").expect("dpdx(p)");
    let dpdy_pos = FILTERED_WGSL.find("dpdy(p)").expect("dpdy(p)");
    let discard_pos = FILTERED_WGSL.find("discard;").expect("discard;");
    assert!(dpdx_pos < discard_pos && dpdy_pos < discard_pos);
}