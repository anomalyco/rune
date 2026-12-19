//! CPU painter modes: degraded painting of scenes that need a GPU, and transparent painting with
//! premultiplied alpha.

use super::*;

#[test]
fn needs_gpu_degradable_classification_covers_every_variant() {
    use super::super::NeedsGpu;

    for reason in [
        NeedsGpu::LinearBlend,
        NeedsGpu::NativeSurface,
        NeedsGpu::LayerBlur,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
        NeedsGpu::Effect,
    ] {
        assert!(reason.is_degradable(), "{reason:?} should be degradable");
    }

    for reason in [
        NeedsGpu::SlugText,
        NeedsGpu::OutlineGlyph,
        NeedsGpu::UnknownKind,
        NeedsGpu::Target,
    ] {
        assert!(!reason.is_degradable(), "{reason:?} must not be degradable");
    }
}

#[test]
fn needs_gpu_cosmetic_classification_and_hard_cause_never_mask_hard_blockers() {
    use super::super::NeedsGpu;
    use crate::render::{KIND_EFFECT, KIND_LAYER, KIND_LAYER_END, LAYER_MASK_PARAM, LAYER_SHADER_PARAM};

    for cosmetic in [
        NeedsGpu::LayerBlur,
        NeedsGpu::LayerMotionBlur,
        NeedsGpu::ScrollFadeBlur,
        NeedsGpu::LayerDropShadow,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
    ] {
        assert!(cosmetic.is_cosmetic_modifier(), "{cosmetic:?} must be cosmetic");
        assert!(cosmetic.is_degradable(), "{cosmetic:?} must also be degradable");
    }

    for hard in [
        NeedsGpu::NativeSurface,
        NeedsGpu::LayerMask,
        NeedsGpu::ElementShader,
        NeedsGpu::Effect,
        NeedsGpu::LinearBlend,
        NeedsGpu::SlugText,
        NeedsGpu::OutlineGlyph,
        NeedsGpu::UnknownKind,
        NeedsGpu::Target,
    ] {
        assert!(!hard.is_cosmetic_modifier(), "{hard:?} must NOT be cosmetic");
    }

    let size = (64u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let box_inst = rect([8.0, 8.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP);
    let layer_blur = Instance {
        rect: [8.0, 8.0, 16.0, 16.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_LAYER, 6.0, 0.0],
        clip: NO_CLIP,
        ..rect([0.0; 4], [0.0; 4], NO_CLIP)
    };
    let layer_end = Instance { params: [0.0, KIND_LAYER_END, 0.0, 0.0], ..rect([0.0; 4], [0.0; 4], NO_CLIP) };

    // Cosmetic-only scene has no hard cause.
    let cosmetic_only = [layer_blur, box_inst, layer_end];
    let scene_cosmetic = Scene::new(&cosmetic_only, &atlas, &images, size, clear);
    assert_eq!(scene_cosmetic.needs_gpu(), Some(NeedsGpu::LayerBlur));
    assert_eq!(scene_cosmetic.hard_needs_gpu_cause(), None);

    // Cosmetic modifier earlier in the frame must NEVER mask a later ElementShader, LayerMask, or Effect.
    let shader_layer = Instance {
        params: [0.0, KIND_LAYER, 0.0, LAYER_SHADER_PARAM],
        ..layer_blur
    };
    let mixed_shader = [layer_blur, box_inst, layer_end, shader_layer, box_inst, layer_end];
    let scene_shader = Scene::new(&mixed_shader, &atlas, &images, size, clear);
    assert_eq!(scene_shader.needs_gpu(), Some(NeedsGpu::LayerBlur));
    assert_eq!(scene_shader.hard_needs_gpu_cause(), Some((NeedsGpu::ElementShader, Some(3))));

    let mask_layer = Instance {
        params: [0.0, KIND_LAYER, 0.0, LAYER_MASK_PARAM],
        ..layer_blur
    };
    let mixed_mask = [layer_blur, box_inst, layer_end, mask_layer, box_inst, layer_end];
    let scene_mask = Scene::new(&mixed_mask, &atlas, &images, size, clear);
    assert_eq!(scene_mask.needs_gpu(), Some(NeedsGpu::LayerBlur));
    assert_eq!(scene_mask.hard_needs_gpu_cause(), Some((NeedsGpu::LayerMask, Some(3))));

    let effect_inst = Instance {
        rect: [32.0, 8.0, 16.0, 16.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        ..box_inst
    };
    let mixed_effect = [layer_blur, box_inst, layer_end, effect_inst];
    let scene_effect = Scene::new(&mixed_effect, &atlas, &images, size, clear).compositor(true);
    assert_eq!(scene_effect.needs_gpu(), Some(NeedsGpu::LayerBlur));
    assert_eq!(scene_effect.hard_needs_gpu_cause(), Some((NeedsGpu::Effect, Some(3))));

    // NativeSurface always takes priority as a hard blocker even with cosmetic modifiers present.
    let scene_native = Scene::new(&cosmetic_only, &atlas, &images, size, clear).native_surfaces(true);
    assert_eq!(scene_native.hard_needs_gpu_cause(), Some((NeedsGpu::NativeSurface, None)));
}

#[test]
fn mixed_linear_blend_prioritizes_unrepresentable_hard_blockers_and_refuses_failed_gpu_native_surface() {
    use super::super::NeedsGpu;
    use crate::render::{
        KIND_EFFECT, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END, LAYER_MASK_PARAM, LAYER_SHADER_PARAM,
    };
    use crate::text::FontSmoothing;

    let size = (64u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let box_inst = rect([8.0, 8.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP);
    let layer_blur = Instance {
        rect: [8.0, 8.0, 16.0, 16.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_LAYER, 6.0, 0.0],
        clip: NO_CLIP,
        ..rect([0.0; 4], [0.0; 4], NO_CLIP)
    };
    let layer_end = Instance {
        params: [0.0, KIND_LAYER_END, 0.0, 0.0],
        ..rect([0.0; 4], [0.0; 4], NO_CLIP)
    };

    // Mixed LinearBlend + NativeSurface must ALWAYS report NativeSurface (never LinearBlend), so a
    // failed-GPU host refuses degraded blank painting on both frame 1 and mid-session.
    let cosmetic_insts = [layer_blur, box_inst, layer_end];
    let mixed_native = Scene::new(&cosmetic_insts, &atlas, &images, size, clear)
        .srgb_blend(false)
        .native_surfaces(true);
    assert_eq!(mixed_native.needs_gpu_cause(), Some((NeedsGpu::NativeSurface, None)));
    assert_eq!(mixed_native.hard_needs_gpu_cause(), Some((NeedsGpu::NativeSurface, None)));
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let why = painter
        .paint(&mixed_native, &mut Target::new(&mut buf, size.0, size.1))
        .unwrap_err();
    assert_eq!(why, NeedsGpu::NativeSurface);
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::gpu::fallback::Policy;
        use crate::window::cpu_first::{
            CpuFirst, CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint, NeedsGpuPolicy,
        };

        assert_eq!(
            CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::Failed, false, why),
            NeedsGpuPolicy {
                paint: NeedsGpuPaint::Unavailable,
                escalation: NeedsGpuEscalation::GpuUnavailable,
            },
        );
        assert_eq!(
            CpuFirst::Auto.needs_gpu_policy(Policy::Automatic, CpuGpuState::Failed, true, why),
            NeedsGpuPolicy {
                paint: NeedsGpuPaint::KeepPreviousFrame,
                escalation: NeedsGpuEscalation::GpuUnavailable,
            },
        );
    }

    // Other unrepresentable hard blockers also take priority over LinearBlend.
    let mixed_slug = Scene::new(&cosmetic_insts, &atlas, &images, size, clear)
        .srgb_blend(false)
        .font_smoothing(FontSmoothing::Slug);
    assert_eq!(mixed_slug.needs_gpu_cause(), Some((NeedsGpu::SlugText, None)));
    assert_eq!(mixed_slug.hard_needs_gpu_cause(), Some((NeedsGpu::SlugText, None)));

    let shader_layer = Instance { params: [0.0, KIND_LAYER, 0.0, LAYER_SHADER_PARAM], ..layer_blur };
    let mixed_shader = [layer_blur, box_inst, layer_end, shader_layer, box_inst, layer_end];
    let scene_shader = Scene::new(&mixed_shader, &atlas, &images, size, clear).srgb_blend(false);
    assert_eq!(scene_shader.needs_gpu_cause(), Some((NeedsGpu::ElementShader, Some(3))));
    assert_eq!(scene_shader.hard_needs_gpu_cause(), Some((NeedsGpu::ElementShader, Some(3))));

    let mask_layer = Instance { params: [0.0, KIND_LAYER, 0.0, LAYER_MASK_PARAM], ..layer_blur };
    let mixed_mask = [layer_blur, box_inst, layer_end, mask_layer, box_inst, layer_end];
    let scene_mask = Scene::new(&mixed_mask, &atlas, &images, size, clear).srgb_blend(false);
    assert_eq!(scene_mask.needs_gpu_cause(), Some((NeedsGpu::LayerMask, Some(3))));
    assert_eq!(scene_mask.hard_needs_gpu_cause(), Some((NeedsGpu::LayerMask, Some(3))));

    let effect_inst = Instance { params: [0.0, KIND_EFFECT, 0.0, 1.0], ..box_inst };
    let mixed_effect = [layer_blur, box_inst, layer_end, effect_inst];
    let scene_effect = Scene::new(&mixed_effect, &atlas, &images, size, clear)
        .srgb_blend(false)
        .compositor(true);
    assert_eq!(scene_effect.needs_gpu_cause(), Some((NeedsGpu::Effect, Some(3))));
    assert_eq!(scene_effect.hard_needs_gpu_cause(), Some((NeedsGpu::Effect, Some(3))));

    let missing_glyph = Instance {
        rect: [12.0, 12.0, 8.0, 12.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        ..box_inst
    };
    let mixed_glyph = [layer_blur, box_inst, layer_end, missing_glyph];
    let scene_glyph = Scene::new(&mixed_glyph, &atlas, &images, size, clear).srgb_blend(false);
    assert_eq!(scene_glyph.needs_gpu_cause(), Some((NeedsGpu::OutlineGlyph, Some(3))));
    assert_eq!(scene_glyph.hard_needs_gpu_cause(), Some((NeedsGpu::OutlineGlyph, Some(3))));

    // LinearBlend paired only with cosmetic modifiers still reports LinearBlend.
    let scene_linear_cosmetic = Scene::new(&cosmetic_insts, &atlas, &images, size, clear).srgb_blend(false);
    assert_eq!(scene_linear_cosmetic.needs_gpu_cause(), Some((NeedsGpu::LinearBlend, None)));
    assert_eq!(scene_linear_cosmetic.hard_needs_gpu_cause(), Some((NeedsGpu::LinearBlend, None)));
}

#[test]
fn missing_or_empty_bitmap_glyph_pages_classify_as_hard_blockers_never_cosmetic() {
    use super::super::NeedsGpu;
    use crate::render::{KIND_GLYPH, KIND_LAYER, KIND_LAYER_END};
    use crate::{Env, Runtime, el, text};

    let size = (64u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let empty_atlas = Atlas::new();
    let images = ImageAtlas::default();
    let box_inst = rect([8.0, 8.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP);
    let layer_blur = Instance {
        rect: [8.0, 8.0, 16.0, 16.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_LAYER, 6.0, 0.0],
        clip: NO_CLIP,
        ..rect([0.0; 4], [0.0; 4], NO_CLIP)
    };
    let layer_end = Instance {
        params: [0.0, KIND_LAYER_END, 0.0, 0.0],
        ..rect([0.0; 4], [0.0; 4], NO_CLIP)
    };
    let bitmap_glyph = |page: f32| Instance {
        rect: [12.0, 12.0, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, page, 1.0],
        uv: [0.0, 0.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..rect([0.0; 4], [0.0; 4], NO_CLIP)
    };

    // Empty page 0, out-of-range page 3, negative page, and NaN page are all hard blockers
    // (never silently omitted in raster::glyph or masked by an earlier cosmetic LayerBlur).
    for page in [0.0, 3.0, -1.0, f32::NAN] {
        let glyph = bitmap_glyph(page);
        let standalone = [box_inst, glyph];
        let scene = Scene::new(&standalone, &empty_atlas, &images, size, clear);
        assert_eq!(scene.needs_gpu_cause(), Some((NeedsGpu::OutlineGlyph, Some(1))), "page={page:?}");
        assert_eq!(scene.hard_needs_gpu_cause(), Some((NeedsGpu::OutlineGlyph, Some(1))), "page={page:?}");

        let mixed = [layer_blur, box_inst, layer_end, glyph];
        let mixed_scene = Scene::new(&mixed, &empty_atlas, &images, size, clear);
        assert_eq!(mixed_scene.needs_gpu(), Some(NeedsGpu::LayerBlur), "page={page:?}");
        assert_eq!(
            mixed_scene.hard_needs_gpu_cause(),
            Some((NeedsGpu::OutlineGlyph, Some(3))),
            "cosmetic LayerBlur must never mask missing/empty glyph page={page:?}",
        );
        let mut painter = CpuPainter::new(1);
        let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
        assert_eq!(
            painter.paint(&mixed_scene.degraded(true), &mut Target::new(&mut buf, size.0, size.1)).unwrap_err(),
            NeedsGpu::OutlineGlyph,
            "degraded paint must refuse missing/empty glyph page={page:?}",
        );
    }

    // A populated CPU bitmap glyph page is NOT flagged as a hard blocker.
    let mut rt = Runtime::new(
        (),
        |_, _| el().size(64.0, 64.0).child(text("Hi")),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    super::super::attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);
    let painter = CpuPainter::new(1);
    painter.fill_masks(&mut rt.core_mut().text.atlas);
    assert!(
        rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.radii[3] <= 0.0),
        "test must exercise a real bitmap KIND_GLYPH instance",
    );
    let populated = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, rt.clear_color());
    assert_eq!(populated.needs_gpu(), None);
    assert_eq!(populated.hard_needs_gpu_cause(), None);
}

#[test]
fn degraded_mode_paints_all_degradable_needs_gpu_scenes_and_refuses_non_degradable() {
    use super::super::NeedsGpu;
    use crate::render::{KIND_EFFECT, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END, shader_consts};
    use crate::text::FontSmoothing;

    let size = (96u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let box_inst = rect([16.0, 16.0, 32.0, 24.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP);

    let paint_degraded = |instances: &[Instance], configure: &dyn Fn(Scene<'_>) -> Scene<'_>| -> Result<Vec<u8>, NeedsGpu> {
        let mut painter = CpuPainter::new(1);
        let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
        let scene = configure(Scene::new(instances, &atlas, &images, size, clear));
        painter.paint(&scene.degraded(true), &mut Target::new(&mut buf, size.0, size.1))?;
        Ok(buf)
    };

    // Baseline plain red box for pixel comparison (BGRA: B=0, G=0, R=255, A=255).
    let pixel_at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * size.0 + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };

    // 1. LayerBlur: exact refuses; degraded paints the layer's contents unblurred.
    let layer_blur = vec![
        Instance {
            rect: [16.0, 16.0, 32.0, 24.0],
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [0.0, KIND_LAYER, 8.0, 0.0],
            clip: NO_CLIP,
            ..rect([0.0; 4], [0.0; 4], NO_CLIP)
        },
        box_inst,
        Instance { params: [0.0, KIND_LAYER_END, 0.0, 0.0], ..rect([0.0; 4], [0.0; 4], NO_CLIP) },
    ];
    let scene = Scene::new(&layer_blur, &atlas, &images, size, clear);
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::LayerBlur));
    assert_eq!(paint(&scene, &mut Target::new(&mut vec![0u8; (size.0 * size.1 * 4) as usize], size.0, size.1), 1).unwrap_err(), NeedsGpu::LayerBlur);
    let px = paint_degraded(&layer_blur, &|s| s).expect("LayerBlur paints degraded");
    assert_eq!(pixel_at(&px, 24, 24), [0, 0, 255, 255]);

    // 2. TurnedLayer: exact refuses; degraded paints unrotated.
    let turned_layer = vec![
        Instance {
            rect: [16.0, 16.0, 32.0, 24.0],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0, 0.35, 0.0, 0.0],
            params: [0.0, KIND_LAYER, 0.0, 0.0],
            clip: NO_CLIP,
            ..rect([0.0; 4], [0.0; 4], NO_CLIP)
        },
        box_inst,
        Instance { params: [0.0, KIND_LAYER_END, 0.0, 0.0], ..rect([0.0; 4], [0.0; 4], NO_CLIP) },
    ];
    assert_eq!(Scene::new(&turned_layer, &atlas, &images, size, clear).needs_gpu(), Some(NeedsGpu::TurnedLayer));
    let px = paint_degraded(&turned_layer, &|s| s).expect("TurnedLayer paints degraded");
    assert_eq!(pixel_at(&px, 24, 24), [0, 0, 255, 255]);

    // 3. Nested BackdropBlur inside a translucent Show::Render layer (plus a top-level BackdropBlur):
    // nested blur is skipped unblurred without breaking the open layer stack, while the layer's
    // own box still composites over the background.
    let nested_backdrop = vec![
        rect([0.0, 0.0, 96.0, 64.0], [0.0, 0.0, 1.0, 1.0], NO_CLIP),
        Instance {
            rect: [0.0, 0.0, 16.0, 16.0],
            params: [6.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            clip: NO_CLIP,
            ..rect([0.0; 4], [0.0; 4], NO_CLIP)
        },
        Instance {
            rect: [16.0, 16.0, 32.0, 24.0],
            fill: [0.0, 0.0, 0.0, 0.5],
            params: [0.0, KIND_LAYER, 0.0, 0.0],
            clip: NO_CLIP,
            ..rect([0.0; 4], [0.0; 4], NO_CLIP)
        },
        Instance {
            rect: [16.0, 16.0, 32.0, 24.0],
            params: [10.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            clip: NO_CLIP,
            ..rect([0.0; 4], [0.0; 4], NO_CLIP)
        },
        box_inst,
        Instance { params: [0.0, KIND_LAYER_END, 0.0, 0.0], ..rect([0.0; 4], [0.0; 4], NO_CLIP) },
    ];
    assert_eq!(Scene::new(&nested_backdrop, &atlas, &images, size, clear).needs_gpu(), Some(NeedsGpu::BackdropBlur));
    let px = paint_degraded(&nested_backdrop, &|s| s).expect("nested BackdropBlur paints degraded");
    // 0.5-opacity red composited over opaque blue -> roughly [128, 0, 128, 255] in BGRA.
    let c = pixel_at(&px, 24, 24);
    assert!(c[2] > 100 && c[0] > 100, "nested layer content must still composite cleanly: {c:?}");

    // 4. Effect with compositor(true): paints blank for effect slot, preserves other rects.
    let effect = vec![
        box_inst,
        Instance { rect: [56.0, 16.0, 24.0, 24.0], params: [0.0, KIND_EFFECT, 0.0, 1.0], clip: NO_CLIP, ..rect([0.0; 4], [0.0; 4], NO_CLIP) },
    ];
    assert_eq!(Scene::new(&effect, &atlas, &images, size, clear).compositor(true).needs_gpu(), Some(NeedsGpu::Effect));
    let px = paint_degraded(&effect, &|s| s.compositor(true)).expect("Effect paints degraded");
    assert_eq!(pixel_at(&px, 24, 24), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&px, 64, 24), [0, 0, 0, 255]);

    // 5. NativeSurface: paints blank for native surface, preserves other rects.
    assert_eq!(Scene::new(&[box_inst], &atlas, &images, size, clear).native_surfaces(true).needs_gpu(), Some(NeedsGpu::NativeSurface));
    let px = paint_degraded(&[box_inst], &|s| s.native_surfaces(true)).expect("NativeSurface paints degraded");
    assert_eq!(pixel_at(&px, 24, 24), [0, 0, 255, 255]);

    // 6. LinearBlend: paints in sRGB encoding.
    assert_eq!(Scene::new(&[box_inst], &atlas, &images, size, clear).srgb_blend(false).needs_gpu(), Some(NeedsGpu::LinearBlend));
    let px = paint_degraded(&[box_inst], &|s| s.srgb_blend(false)).expect("LinearBlend paints degraded");
    assert_eq!(pixel_at(&px, 24, 24), [0, 0, 255, 255]);

    // Non-degradable reasons MUST still fail in degraded mode, even when paired with a degradable one.
    assert_eq!(paint_degraded(&layer_blur, &|s| s.font_smoothing(FontSmoothing::Slug)), Err(NeedsGpu::SlugText));

    let slug_glyph = vec![
        box_inst,
        Instance {
            rect: [20.0, 20.0, 10.0, 10.0],
            radii: [0.0, 0.0, 0.0, 1.0],
            border: [0.0, 0.0, 0.0, shader_consts::OUTLINE_MODE_SLUG as f32],
            params: [0.0, KIND_GLYPH, 0.0, 1.0],
            clip: NO_CLIP,
            ..rect([0.0; 4], [0.0; 4], NO_CLIP)
        },
    ];
    assert_eq!(paint_degraded(&slug_glyph, &|s| s.srgb_blend(false)), Err(NeedsGpu::OutlineGlyph));

    let unknown = vec![Instance { params: [0.0, 99.0, 0.0, 1.0], ..box_inst }];
    assert_eq!(paint_degraded(&unknown, &|s| s.srgb_blend(false)), Err(NeedsGpu::UnknownKind));

    let mut painter = CpuPainter::new(1);
    let mut small = vec![0u8; 4];
    assert_eq!(
        painter.paint(&Scene::new(&layer_blur, &atlas, &images, size, clear).degraded(true), &mut Target::new(&mut small, 1, 1)).unwrap_err(),
        NeedsGpu::Target
    );
}

#[test]
fn transparent_cpu_painter_clears_to_zero_alpha_and_premultiplies_translucent_pixels() {
    let size = (64u32, 32u32);
    let atlas = Atlas::new();
    let images = ImageAtlas::default();

    // 1. Transparent window (clear_color == [0.0; 4]): untouched pixels are fully transparent
    // [0, 0, 0, 0] BGRA, and a 50%-alpha red card is premultiplied BGRA (B=0, G=0, R≈128, A≈128).
    let translucent_red = Color { r: 1.0, g: 0.0, b: 0.0, a: 0.5 }.premul_srgb(1.0);
    let card = rect([16.0, 8.0, 32.0, 16.0], translucent_red, NO_CLIP);
    let mut painter = CpuPainter::new(1);
    let mut transparent_buf = vec![0xAAu8; (size.0 * size.1 * 4) as usize];
    painter
        .paint(
            &Scene::new(&[card], &atlas, &images, size, [0.0; 4]).srgb_blend(true),
            &mut Target::new(&mut transparent_buf, size.0, size.1),
        )
        .expect("transparent CPU paint");
    let px = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * size.0 + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    assert_eq!(px(&transparent_buf, 2, 2), [0, 0, 0, 0], "empty area must be clear zero alpha");
    let inside = px(&transparent_buf, 24, 14);
    assert_eq!(inside[0], 0);
    assert_eq!(inside[1], 0);
    assert!((inside[2] as i32 - 128).abs() <= 1, "premultiplied R: {inside:?}");
    assert!((inside[3] as i32 - 128).abs() <= 1, "premultiplied A: {inside:?}");

    // 2. Opaque fallback (e.g. X11 24-bit visual without ARGB, rt.transparent == false):
    // clear_color carries the opaque theme background so untouched pixels have alpha 255 and
    // show the theme background rather than transparent black.
    let bg = [0.2, 0.4, 0.6, 1.0];
    let mut opaque_buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut opaque_painter = CpuPainter::new(1);
    opaque_painter
        .paint(
            &Scene::new(&[card], &atlas, &images, size, bg).srgb_blend(true),
            &mut Target::new(&mut opaque_buf, size.0, size.1),
        )
        .expect("opaque fallback CPU paint");
    let corner = px(&opaque_buf, 2, 2);
    assert_eq!(corner[3], 255, "opaque fallback must paint solid background alpha");
    assert!(corner[0] > 140 && corner[1] > 90 && corner[2] > 40, "expected theme bg BGRA, got {corner:?}");
}

#[test]
fn transparent_cpu_painter_matches_gpu_corpus_and_premultiplied_bgra_invariant() {
    use crate::{Env, Pixels as ImagePixels, Runtime, col, el, row, text};

    let (w, h) = (256u32, 160u32);
    let mut img_bytes = vec![0u8; 16 * 16 * 4];
    for y in 0..16u32 {
        for x in 0..16u32 {
            let i = ((y * 16 + x) * 4) as usize;
            img_bytes[i] = (x * 16) as u8;
            img_bytes[i + 1] = (y * 16) as u8;
            img_bytes[i + 2] = 200;
            img_bytes[i + 3] = 220;
        }
    }
    let img = ImagePixels::new();
    img.set(16, 16, img_bytes);

    fn corpus(img: &ImagePixels, _: &mut crate::Cx<ImagePixels>) -> crate::El {
        col()
            .w_full()
            .h_full()
            .padding(12.0)
            .gap(8.0)
            .child(
                row()
                    .gap(8.0)
                    .child(
                        el().size(64.0, 40.0)
                            .radius(10.0)
                            .fill(Color { r: 0.12, g: 0.16, b: 0.24, a: 0.85 })
                            .border(2.0, Color { r: 0.35, g: 0.7, b: 1.0, a: 0.9 })
                            .shadow(4.0, 8.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.45 }),
                    )
                    .child(
                        el().size(64.0, 40.0)
                            .radius(8.0)
                            .linear_gradient(45.0, [(0.0, Color { r: 0.9, g: 0.2, b: 0.4, a: 0.8 }), (1.0, Color { r: 0.2, g: 0.5, b: 0.95, a: 0.7 })]),
                    )
                    .child(
                        el().size(40.0, 40.0)
                            .radius(6.0)
                            .opacity(0.65)
                            .fill(Color { r: 0.2, g: 0.8, b: 0.4, a: 0.9 })
                            .child(el().size(16.0, 16.0).pixels(img)),
                    ),
            )
            .child(
                el().padding(8.0)
                    .radius(8.0)
                    .fill(Color { r: 0.08, g: 0.09, b: 0.12, a: 0.9 })
                    .child(text("CPU Overlay 123").color(Color { r: 0.95, g: 0.97, b: 1.0, a: 1.0 })),
            )
    }

    let mut rt = Runtime::new(img, corpus, (w as f32, h as f32), Env::new(true, 1.0));
    rt.core_mut().transparent = true;
    super::super::attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);

    let mut painter = CpuPainter::new(1);
    painter.fill_masks(&mut rt.core_mut().text.atlas);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4])
        .lcd(false)
        .srgb_blend(true);
    let mut cpu_px = vec![0x55u8; (w * h * 4) as usize];
    painter
        .paint(&scene, &mut Target::new(&mut cpu_px, w, h))
        .expect("transparent corpus paints on CPU");

    // 1. Untouched corner must be clear zero-alpha BGRA [0, 0, 0, 0].
    assert_eq!(&cpu_px[0..4], &[0, 0, 0, 0], "untouched overlay pixel must clear to zero alpha");
    // 2. Every pixel must satisfy the premultiplied BGRA invariant required by ULW_ALPHA.
    let mut non_zero = 0usize;
    for px in cpu_px.as_chunks::<4>().0 {
        assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3], "premultiplied BGRA violated: {px:?}");
        if px[3] > 0 { non_zero += 1; }
    }
    assert!(non_zero > 500, "corpus should draw visible translucent content");

    // 3. Compare against Rune's GPU renderer on the exact same instances/atlas/images.
    let Some(gpu) = Gpu::test_headless() else { return };

    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(true);
    let rt_core = rt.core_mut();
    let prev_lcd = rt_core.text.atlas.lcd;
    rt_core.text.atlas.lcd = false;
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt_core.images);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt_core.text.atlas, &rt_core.instances, (w, h));
    rt_core.text.atlas.lcd = prev_lcd;
    let target = Offscreen::with_format(&gpu.device, w, h, format);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let gpu_px = target.read(&gpu.device);

    let d = drift(
        Pixels::bgra(&cpu_px, w, h, w as usize * 4),
        Pixels::bgra(&gpu_px, w, h, w as usize * 4),
    );
    assert!(d.max <= 1, "transparent CPU overlay corpus drifted > 1/255 from GPU: {d:?}");
}
