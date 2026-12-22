//! Unit tests for backdrop-blur prefix signature reuse, fused instance scanning, and bounded
//! `effect_target` enclosing-layer lookup.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;

#[cfg(not(target_arch = "wasm32"))]
use super::{BackdropBlurPrefixFxExt as _, PrefixSigHit};
use super::{PrefixSigCache, scan_instance_prefix};
#[cfg(not(target_arch = "wasm32"))]
use crate::RendererFxAccessExt as _;
use crate::backdrop_blur::BackdropPrefixSig;
#[cfg(not(target_arch = "wasm32"))]
use crate::backdrop_blur::draw::BackdropBlurDrawFxExt as _;
use crate::hash_bits;
use crate::layers::cutout::InlineCutout;
use crate::layers::encode::innermost_enclosing_layer;
use crate::layers::{Layer, Planned};
use crate::layers_core::LayersCore;
use crate::pipelines::cache::UberKey;
use crate::{
    Blend, BlendMode, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_IMAGE,
    KIND_LAYER, KIND_LAYER_END, KIND_RECT, LayerFilter, NO_CLIP,
};

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance { Instance { rect, fill, clip: NO_CLIP, params: [0.0, KIND_RECT, 0.0, 1.0], ..Zeroable::zeroed() } }
fn glyph_inst(rect: [f32; 4]) -> Instance { Instance { rect, fill: [1.0; 4], clip: NO_CLIP, params: [0.0, KIND_GLYPH, 0.0, 0.0], ..Zeroable::zeroed() } }
fn image_inst(rect: [f32; 4], page: f32) -> Instance { Instance { rect, fill: [1.0; 4], clip: NO_CLIP, params: [page, KIND_IMAGE, 0.0, 0.0], ..Zeroable::zeroed() } }
fn blur_inst(rect: [f32; 4], sigma: f32) -> Instance { Instance { rect, fill: [0.0, 0.0, 0.0, 1.0], clip: NO_CLIP, params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0], ..Zeroable::zeroed() } }
fn kind_inst(kind: f32) -> Instance { Instance { rect: [0.0; 4], fill: [0.0; 4], clip: NO_CLIP, params: [0.0, kind, 0.0, 1.0], ..Zeroable::zeroed() } }

fn make_layer(begin: u32, end: u32, parent: Option<usize>) -> Layer {
    Layer {
        begin, end, parent, edges: [0.0; 4], vis: [0.0; 4], clip: NO_CLIP, limit: NO_CLIP,
        fade: [0; 4], opacity: 1.0, blend: Blend::SourceOver, blend_mode: BlendMode::Normal,
        isolated: false, filter: LayerFilter::Linear, mips: false, blur: 0.0, blur_atlas: false,
        shader: None, mask: None, motion_blur: None, motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None, drop_shadow: None, drop_shadow_reach: [0.0; 4],
        fade_stops: None, support: 0.0, cache: None, cached_hit: false, planned: Planned::Inline,
        turn: None, free: false, hw_bilinear: false, frame: [0.0; 4], hole: [0.0; 4],
        inline_cutout: InlineCutout::None,
    }
}

fn ref_scan_prefix(prefix: &[Instance], layers: &LayersCore) -> Option<((u64, u64), bool, bool)> {
    let (mut h1, mut h2) = hash_bits::hash_instances(prefix);
    let (mut has_glyph, mut has_spatial) = (false, false);
    for (idx, inst) in prefix.iter().enumerate() {
        has_spatial |= inst.spatial_id() != 0;
        match inst.kind() {
            Some(crate::Kind::Effect) => return None,
            Some(crate::Kind::Image) => {
                if !inst.params[0].is_finite() || inst.params[0] < 0.0 { return None; }
                let page = inst.params[0] as usize;
                let (p, cv, bv) = (
                    page as u64,
                    layers.page_bindings.image_content_version(page),
                    layers.page_bindings.image_bind_version(page),
                );
                hash_bits::mix_words(&mut h1, &mut h2, &[
                    0x494d_4750, idx as u32, p as u32, (p >> 32) as u32,
                    cv as u32, (cv >> 32) as u32, bv as u32, (bv >> 32) as u32,
                ]);
            }
            Some(crate::Kind::Glyph) | None => has_glyph = true,
            _ => {}
        }
    }
    Some(((h1, h2), has_glyph, has_spatial))
}

#[test]
fn scan_instance_prefix_matches_reference_bit_for_bit() {
    let mut layers = LayersCore::default();
    layers.resize_image_versions(4);
    layers.bump_image_version(0); layers.bump_image_page_content(1);
    layers.bump_image_version(3); layers.bump_image_page_content(3);

    assert_eq!(scan_instance_prefix(&[], &layers.page_bindings), ref_scan_prefix(&[], &layers));
    let single = [rect_inst([1.0, 2.0, 3.0, 4.0], [0.2, 0.4, 0.6, 1.0])];
    let got_single = scan_instance_prefix(&single, &layers.page_bindings).expect("valid");
    assert_eq!(Some(got_single), ref_scan_prefix(&single, &layers));
    assert!(!got_single.1 && !got_single.2);

    // 12 images spills the inline SmallVec(8) while keeping exact parity with hash_instances.
    let mut many = vec![kind_inst(KIND_LAYER), rect_inst([0.0, 0.0, 64.0, 64.0], [1.0; 4]), kind_inst(KIND_LAYER_END)];
    for i in 0..12u32 {
        many.push(image_inst([i as f32, 0.0, 8.0, 8.0], if i == 11 { 99.0 } else { (i % 4) as f32 }));
    }
    many.push(blur_inst([8.0, 8.0, 24.0, 24.0], 6.0));
    let got_many = scan_instance_prefix(&many, &layers.page_bindings).expect("valid");
    assert_eq!(Some(got_many), ref_scan_prefix(&many, &layers));
    assert!(!got_many.1 && !got_many.2);

    layers.bump_image_page_content(0);
    let got_bumped = scan_instance_prefix(&many, &layers.page_bindings).expect("valid");
    assert_eq!(Some(got_bumped), ref_scan_prefix(&many, &layers));
    assert_ne!(got_bumped.0, got_many.0);

    let g_case = [single[0], glyph_inst([2.0, 2.0, 8.0, 12.0])];
    let u_case = [kind_inst(999.0)];
    let s_case = [single[0].with_spatial_id(3)];
    for (slice, exp_glyph, exp_spatial) in [(&g_case[..], true, false), (&u_case[..], true, false), (&s_case[..], false, true)] {
        let got = scan_instance_prefix(slice, &layers.page_bindings).expect("valid");
        assert_eq!(Some(got), ref_scan_prefix(slice, &layers));
        assert_eq!((got.1, got.2), (exp_glyph, exp_spatial));
    }

    assert_eq!(scan_instance_prefix(&[single[0], kind_inst(KIND_EFFECT)], &layers.page_bindings), None);
    for bad in [-1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(scan_instance_prefix(&[image_inst([0.0; 4], bad)], &layers.page_bindings), None);
    }
}

#[test]
fn prefix_sig_cache_predicates_cover_all_invalidation_inputs() {
    let classic = UberKey::Classic { precompiled: false };
    let windfoil = UberKey::Windfoil { precompiled: true };
    let header = BackdropPrefixSig {
        viewport: (128, 128), pyramid_size: [64, 64], pyramid_gen: 2, srgb_blend: true,
        byte_source: true, fade_stops: [0, 1], uber_key: classic, atlas_gen: 0,
        prefix_len: 101, hash: (0, 0),
    };
    let cache = PrefixSigCache {
        sig: BackdropPrefixSig { hash: (11, 22), ..header }, instance_hash: (33, 44),
        last_at: 100, buffer_gen: 5, prepare_seq: 10, image_mutation_gen: 7, layers_stamp: 3,
        bindings: 9, lcd_frame: false, has_glyph: false, has_prefix_layers: false, has_surfaces: false,
    };
    assert!(cache.matches_instance_prefix(100, 5, 101, 11, 7));
    for (la, bg, ul, seq, img) in [
        (100, 5, 100, 11, 7), (100, 5, 0, 11, 7), (99, 5, 200, 11, 7), (101, 5, 200, 11, 7),
        (100, 6, 200, 11, 7), (100, 0, 200, 11, 7), (100, 5, 200, 10, 7), (100, 5, 200, 12, 7),
        (100, 5, 200, 11, 8),
    ] {
        assert!(!cache.matches_instance_prefix(la, bg, ul, seq, img));
    }
    assert!(PrefixSigCache { prepare_seq: u64::MAX, ..cache }.matches_instance_prefix(100, 5, 101, 1, 7));
    assert!(!PrefixSigCache { prepare_seq: 0, ..cache }.matches_instance_prefix(100, 5, 101, 1, 7));

    // Without glyphs, atlas/bindings/lcd_frame changes still hit O(1) full reuse.
    assert!(cache.matches_full(false, false, 3, 99, 88, true, header));
    assert!(!cache.matches_full(true, false, 3, 0, 9, false, header)
        && !cache.matches_full(false, true, 3, 0, 9, false, header)
        && !cache.matches_full(false, false, 4, 0, 9, false, header)
        && !PrefixSigCache { has_prefix_layers: true, ..cache }.matches_full(false, false, 3, 0, 9, false, header)
        && !PrefixSigCache { has_surfaces: true, ..cache }.matches_full(false, false, 3, 0, 9, false, header));
    for bad in [
        BackdropPrefixSig { viewport: (256, 128), ..header }, BackdropPrefixSig { pyramid_size: [128, 64], ..header },
        BackdropPrefixSig { pyramid_gen: 3, ..header }, BackdropPrefixSig { srgb_blend: false, ..header },
        BackdropPrefixSig { byte_source: false, ..header }, BackdropPrefixSig { fade_stops: [0, 2], ..header },
        BackdropPrefixSig { uber_key: windfoil, ..header }, BackdropPrefixSig { prefix_len: 102, ..header },
    ] {
        assert!(!cache.matches_full(false, false, 3, 0, 9, false, bad));
    }

    let glyph_cache = PrefixSigCache {
        has_glyph: true, sig: BackdropPrefixSig { atlas_gen: 4, ..cache.sig }, ..cache
    };
    assert!(glyph_cache.matches_full(false, false, 3, 4, 9, false, header)
        && !glyph_cache.matches_full(false, false, 3, 5, 9, false, header)
        && !glyph_cache.matches_full(false, false, 3, 4, 10, false, header)
        && !glyph_cache.matches_full(false, false, 3, 4, 9, true, header));
}

#[test]
fn innermost_enclosing_layer_matches_linear_rposition() {
    let plans = [
        vec![], vec![make_layer(5, 10, None)], vec![make_layer(0, 1, None), make_layer(4, 4, None)],
        vec![make_layer(1, 30, None), make_layer(3, 25, Some(0)), make_layer(5, 20, Some(1)), make_layer(7, 9, Some(2)), make_layer(12, 18, Some(2))],
        vec![make_layer(0, 2, None), make_layer(3, 5, None), make_layer(8, 12, None), make_layer(15, 15, None), make_layer(20, 28, None)],
        vec![make_layer(2, 20, None), make_layer(6, 20, Some(0)), make_layer(6, 14, Some(1)), make_layer(10, 20, Some(0)), make_layer(22, 30, None)],
    ];
    for plan in &plans {
        for at in (0..=40).chain([u32::MAX]) {
            assert_eq!(innermost_enclosing_layer(plan, at), plan.iter().rposition(|l| at > l.begin && at < l.end), "at={at}");
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = rune_gpu::Backends::NOOP;
        desc.backend_options.noop.enable = true;
        let inst = rune_gpu::Instance::new(desc);
        let adapter = rune_core::task::block_on(inst.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    { None }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prefix_sig_cache_reuses_and_invalidates_on_renderer_prepare() {
    crate::install_fx_bootstrap();
    crate::backdrop_blur::register_backdrop_blur();
    let Some((device, queue)) = test_device_and_queue() else { return };
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    let mut atlas = rune_text::Atlas::new();
    let vp = (128u32, 128u32);
    let mut instances = vec![
        rect_inst([0.0, 0.0, 128.0, 128.0], [0.1, 0.2, 0.3, 1.0]), glyph_inst([16.0, 16.0, 8.0, 12.0]),
        blur_inst([16.0, 16.0, 48.0, 32.0], 4.0), rect_inst([0.0, 0.0, 4.0, 4.0], [0.9, 0.1, 0.1, 1.0]),
    ];
    let probe = |r: &mut crate::Renderer, insts: &[Instance], bs: bool| {
        let saved = r.uploads.prepare_seq;
        r.uploads.prepare_seq = saved.wrapping_add(1).max(1);
        let (sig, _, hit) = r.resolve_backdrop_prefix_sig_inner(insts, vp, bs, true);
        r.uploads.prepare_seq = saved;
        assert_eq!(sig, r.compute_backdrop_prefix_sig(insts, vp, bs));
        (sig, hit)
    };

    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let gen1 = renderer.uploads.buffer_gen;
    assert_eq!(renderer.layers.unchanged_prefix, (gen1, 0));
    let sig1 = renderer.backdrop_blur_fx().unwrap().prepared_prefix_sig.expect("sig1");
    let bs = sig1.byte_source;
    assert_eq!(Some(sig1), renderer.compute_backdrop_prefix_sig(&instances, vp, bs));
    assert_eq!(renderer.backdrop_blur_fx().unwrap().prefix_sig_cache.unwrap().last_at, 2);

    // Edit strictly after last_at = 2 hits O(1) full cache reuse.
    instances[3] = rect_inst([0.0, 0.0, 4.0, 4.0], [0.2, 0.8, 0.4, 1.0]);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert_eq!(renderer.layers.unchanged_prefix, (gen1, 3));
    assert_eq!(renderer.backdrop_blur_fx().unwrap().prepared_prefix_sig, Some(sig1));
    assert_eq!(probe(&mut renderer, &instances, bs), (Some(sig1), PrefixSigHit::Full));

    // Matched-UI no-op prepare reports the full slice unchanged and reuses on steady byte_source.
    renderer.next_instances(1, None, &instances);
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    assert_eq!(renderer.layers.unchanged_prefix, (gen1, instances.len()));
    let sig_plain = renderer.backdrop_blur_fx().unwrap().prepared_prefix_sig.expect("plain");
    assert_eq!(probe(&mut renderer, &instances, sig_plain.byte_source), (Some(sig_plain), PrefixSigHit::Full));

    // first_changed <= last_at, last_at shift, and buffer_gen bump all miss and match fresh.
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    renderer.layers.unchanged_prefix = (gen1, 2);
    assert_eq!(probe(&mut renderer, &instances, bs).1, PrefixSigHit::Miss);
    renderer.layers.unchanged_prefix = (gen1, 10);
    renderer.backdrop_blur_fx_mut().unwrap().prefix_sig_cache.as_mut().unwrap().last_at = 3;
    assert_eq!(probe(&mut renderer, &instances, bs).1, PrefixSigHit::Miss);
    renderer.backdrop_blur_fx_mut().unwrap().prefix_sig_cache.as_mut().unwrap().last_at = 2;

    renderer.uploads.invalidate_ui_baseline();
    let gen2 = renderer.uploads.buffer_gen;
    assert_ne!(gen2, gen1);
    assert_eq!(probe(&mut renderer, &instances, bs).1, PrefixSigHit::Miss);
    renderer.layers.unchanged_prefix = (gen2, 10);
    assert_eq!(probe(&mut renderer, &instances, bs).1, PrefixSigHit::Miss);
    // Two matched-UI no-op prepares wake Hashes -> Shadow while preserving full unchanged_len.
    for _ in 0..2 {
        renderer.next_instances(2, None, &instances);
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    }
    assert_eq!(renderer.layers.unchanged_prefix, (gen2, instances.len()));
    assert_eq!(probe(&mut renderer, &instances, bs), (Some(sig1), PrefixSigHit::Full));

    // image_mutation_gen, layers_stamp, atlas_content_gen, bindings, and lcd_frame invalidations.
    renderer.layers.bump_image_content_gen();
    assert_eq!(probe(&mut renderer, &instances, bs).1, PrefixSigHit::Miss);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);

    let had_fx = renderer.layers.fx.is_some();
    renderer.layers_fx_mut().frame_stamp += 1;
    assert_eq!(probe(&mut renderer, &instances, bs).1, PrefixSigHit::InstancePrefix);
    if had_fx { renderer.layers_fx_mut().frame_stamp -= 1; } else { renderer.layers.fx = None; }

    let mutators: [fn(&mut crate::Renderer); 3] = [
        |r| r.layers.bump_atlas_content_gen(),
        |r| r.layers.bindings += 1,
        |r| r.lcd_frame = !r.lcd_frame,
    ];
    for mutate in mutators {
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
        let prev = renderer.backdrop_blur_fx().unwrap().prepared_prefix_sig;
        mutate(&mut renderer);
        let (after, hit) = probe(&mut renderer, &instances, bs);
        assert!(hit == PrefixSigHit::InstancePrefix && after != prev);
    }

    // Prefix edit, out-of-band direct prepare, spatial_id != 0, idle viewport, forget, and drop.
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let before_edit = renderer.backdrop_blur_fx().unwrap().prepared_prefix_sig.unwrap();
    instances[0] = rect_inst([0.0, 0.0, 128.0, 128.0], [0.7, 0.2, 0.3, 1.0]);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert_eq!(renderer.layers.unchanged_prefix.1, 0);
    assert_ne!(renderer.backdrop_blur_fx().unwrap().prepared_prefix_sig, Some(before_edit));

    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    instances[0] = rect_inst([0.0, 0.0, 128.0, 128.0], [0.3, 0.9, 0.1, 1.0]);
    renderer.prepare_backdrop_blur_impl(&device, &queue, &instances, vp, bs, false, false);
    assert_eq!(renderer.backdrop_blur_fx().unwrap().prepared_prefix_sig, renderer.compute_backdrop_prefix_sig(&instances, vp, bs));
    assert!(renderer.backdrop_blur_fx().unwrap().prefix_sig_cache.is_none());

    instances[0] = instances[0].with_spatial_id(1);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(renderer.backdrop_blur_fx().unwrap().prefix_sig_cache.is_none());
    assert_eq!(renderer.backdrop_blur_fx().unwrap().prepared_prefix_sig, renderer.compute_backdrop_prefix_sig(&instances, vp, bs));

    instances[0] = rect_inst([0.0, 0.0, 128.0, 128.0], [0.4, 0.4, 0.4, 1.0]);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    renderer.backdrop_blur_fx_mut().unwrap().invalidate_prefix_sig();
    assert!(renderer.backdrop_blur_fx().unwrap().prefix_sig_cache.is_none());
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let cap = renderer.backdrop_blur_fx().unwrap().inputs.capacity();
    renderer.prepare_backdrop_blur_impl(&device, &queue, &instances, (0, 0), bs, false, false);
    assert!(renderer.backdrop_blur_fx().unwrap().prefix_sig_cache.is_none());
    assert_eq!(renderer.backdrop_blur_fx().unwrap().inputs.capacity(), cap);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let gen3 = renderer.uploads.buffer_gen;
    renderer.uploads.forget_instances();
    assert_ne!(renderer.uploads.buffer_gen, gen3);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert_eq!(renderer.layers.unchanged_prefix.1, 0);
    renderer.backdrop_blur_fx_mut().unwrap().drop_pyramid();
    assert!(renderer.backdrop_blur_fx().unwrap().prefix_sig_cache.is_none());
}
