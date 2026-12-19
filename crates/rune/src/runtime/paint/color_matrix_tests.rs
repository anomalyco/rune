//! Deterministic integration tests for 5×4 sRGB [`ColorMatrix`] filters on [`El`]: builder
//! normalization & zero cold-allocation invariants, left-to-right chaining, nested ancestor/child
//! composition, interaction with `El::brightness`, sRGB & linear-light premultiplied instance
//! output, `cpu_boot` BGRA8 pixel parity, `same_visual` / `PaintKeep` / `El::cache` invalidation,
//! `Runtime::paint_at_scale`, `Runtime::frame_snapshot`, versioned shapes, and hot struct sizes.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;

use crate::color::{Color, srgb_decode, srgb_encode};
use crate::color_matrix::ColorMatrix;
use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::{LAYER_DROP_SHADOW_PARAM, pack_u64_f32};
use crate::runtime::commit::memo_reuse::same_visual;
use crate::runtime::paint::inh::{Inh, InhCold, InhMod, inh_keys};
use crate::{Cx, El, Env, PaintCommand, Runtime, Shadow, col, el, text};

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx4(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    (0..4).all(|i| approx(a[i], b[i], eps))
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn rgba_at(bgra: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]]
}

fn enable_strict_keep<S: 'static>(_rt: &mut Runtime<S>) {
    #[cfg(debug_assertions)]
    {
        _rt.core_mut().paint.keep.or_insert().strict_check = true;
    }
}

fn assert_no_keep_mismatches<S: 'static>(_rt: &Runtime<S>) {
    #[cfg(debug_assertions)]
    assert_eq!(_rt.core().paint.keep.or_init().check_mismatches, 0);
}

#[test]
fn struct_sizes_and_cold_allocation_invariants_hold() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
        assert_eq!(std::mem::size_of::<crate::el::Visual>(), 32, "Visual must remain 32 bytes");
        assert!(std::mem::size_of::<crate::Tx>() <= 400, "Tx grew past 400 bytes: {}", std::mem::size_of::<crate::Tx>());
        assert!(std::mem::size_of::<Inh>() <= 96, "Inh grew past 96 bytes: {}", std::mem::size_of::<Inh>());
    }

    // Identity, neutral, and non-finite inputs never allocate VisualCold.
    let noops = [
        el().color_matrix(ColorMatrix::IDENTITY),
        el().color_matrix(ColorMatrix::from_array([f32::NAN; 20])),
        el().color_matrix(ColorMatrix::from_array([f32::INFINITY; 20])),
        el().grayscale(0.0),
        el().grayscale(-1.0),
        el().grayscale(f32::NAN),
        el().saturate(1.0),
        el().saturate(f32::INFINITY),
        el().contrast(1.0),
        el().contrast(f32::NEG_INFINITY),
        el().sepia(0.0),
        el().invert(0.0),
        el().hue_rotate(0.0),
        el().hue_rotate(f32::NAN),
    ];
    for (idx, item) in noops.iter().enumerate() {
        assert!(item.vis.cold.is_empty(), "noop builder #{idx} allocated VisualCold");
    }

    // Chained double inversion cancels back to None.
    let cancelled = el().invert(1.0).invert(1.0);
    assert!(cancelled.vis.color_matrix.is_none(), "invert(1).invert(1) collapses to None");

    // Replacing with IDENTITY or non-finite clears an existing matrix.
    let cleared = el().sepia(0.8).color_matrix(ColorMatrix::IDENTITY);
    assert!(cleared.vis.color_matrix.is_none());
    let cleared_nan = el().sepia(0.8).color_matrix(ColorMatrix::from_array([f32::NAN; 20]));
    assert!(cleared_nan.vis.color_matrix.is_none());

    // Convenience methods compose left-to-right while color_matrix replaces.
    let chained = el().saturate(1.6).contrast(1.2);
    let expected = ColorMatrix::saturate(1.6).then(ColorMatrix::contrast(1.2));
    assert_eq!(chained.vis.color_matrix.as_deref().copied(), Some(expected));
    let replaced = chained.color_matrix(ColorMatrix::grayscale(0.5));
    assert_eq!(replaced.vis.color_matrix.as_deref().copied(), Some(ColorMatrix::grayscale(0.5)));
}

#[test]
fn plain_tree_allocates_zero_inh_cold_and_inh_keys_track_color_matrix() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(100.0, 100.0).child(el().size(40.0, 40.0).fill(Color::WHITE))
    }
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().paint.inh_cold.len(), 0);

    let inh = Inh::default();
    let mut a = InhCold::DEFAULT;
    let mut b = InhCold::DEFAULT;
    let no_clips = (crate::render::NO_CLIP, crate::render::NO_CLIP);
    let k_default = inh_keys(&inh, &InhMod::DEFAULT, &InhCold::DEFAULT, true, no_clips);
    a.color_matrix = Some(ColorMatrix::grayscale(1.0));
    b.color_matrix = Some(ColorMatrix::sepia(1.0));
    let ka = inh_keys(&inh, &InhMod::DEFAULT, &a, false, no_clips);
    let kb = inh_keys(&inh, &InhMod::DEFAULT, &b, false, no_clips);
    assert_ne!(k_default, ka);
    assert_ne!(ka, kb);
}

#[test]
fn same_visual_and_runtime_updates_track_color_matrix_toggle() {
    let plain = el().size(40.0, 40.0).fill(Color::WHITE);
    let grey = el().size(40.0, 40.0).fill(Color::WHITE).grayscale(1.0);
    let sat0 = el().size(40.0, 40.0).fill(Color::WHITE).saturate(0.0);
    let sepia = el().size(40.0, 40.0).fill(Color::WHITE).sepia(1.0);

    assert!(!same_visual(&plain.vis, &grey.vis));
    assert!(same_visual(&grey.vis, &sat0.vis));
    assert!(!same_visual(&grey.vis, &sepia.vis));

    struct ToggleState {
        on: bool,
        sample: Color,
    }
    fn view(s: &ToggleState, _: &mut Cx<ToggleState>) -> El {
        let box_el = el().key("card").size(40.0, 40.0).fill(s.sample);
        let box_el = if s.on { box_el.invert(1.0) } else { box_el };
        el().size(80.0, 80.0).child(box_el)
    }

    let sample = Color { r: srgb_decode(0.8), g: srgb_decode(0.2), b: srgb_decode(0.4), a: 1.0 };
    let mut rt = Runtime::new(ToggleState { on: false, sample }, view, (80.0, 80.0), Env::new(true, 1.0));
    enable_strict_keep(&mut rt);
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    let r0 = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("rect");
    assert!(approx4(r0.fill, sample.premul_srgb(1.0), 1e-4));

    rt.update(|s, tx| {
        s.on = true;
        tx.instant();
    });
    rt.frame(0.016);
    assert_no_keep_mismatches(&rt);
    let r1 = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("rect");
    assert!(approx4(r1.fill, ColorMatrix::invert(1.0).apply(sample).premul_srgb(1.0), 1e-4));

    rt.update(|s, tx| {
        s.on = false;
        tx.instant();
    });
    rt.frame(0.032);
    assert_no_keep_mismatches(&rt);
    let r2 = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("rect");
    assert!(approx4(r2.fill, sample.premul_srgb(1.0), 1e-4));
}

#[test]
fn filters_apply_in_srgb_and_linear_without_layers_and_compose_child_then_parent() {
    #[derive(Clone, Copy)]
    struct Palette {
        base: Color,
        border_c: Color,
        grad_top: Color,
        grad_bot: Color,
        shadow_c: Color,
        child_c: Color,
        double_b: ColorMatrix,
    }
    fn view(p: &Palette, _: &mut Cx<Palette>) -> El {
        col()
            .size(200.0, 260.0)
            .child(
                el().size(40.0, 40.0)
                    .fill(p.base)
                    .border(2.0, p.border_c)
                    .grayscale(1.0),
            )
            .child(
                el().size(40.0, 40.0)
                    .invert(1.0)
                    .child(el().size(30.0, 30.0).fill(p.child_c).color_matrix(p.double_b)),
            )
            .child(
                el().size(40.0, 40.0)
                    .fill(p.child_c)
                    .brightness(2.0)
                    .invert(1.0),
            )
            .child(
                el().size(40.0, 40.0)
                    .gradient(p.grad_top, p.grad_bot)
                    .sepia(1.0),
            )
            .child(
                el().size(40.0, 40.0)
                    .radial_gradient([0.5, 0.5], 1.0, [(0.0, p.grad_top), (1.0, p.grad_bot)])
                    .hue_rotate(FRAC_PI_2),
            )
            .child(
                el().size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .box_shadow(Shadow {
                        x: 0.0,
                        y: 4.0,
                        blur: 8.0,
                        spread: 0.0,
                        color: p.shadow_c,
                        inset: false,
                    })
                    .grayscale(1.0),
            )
    }

    // Non-commutative pair: child doubles brightness, parent inverts.
    // On r = 0.3: child -> 0.6, parent -> 0.4 (reverse would be 0.7 -> 1.4 clamped to 1.0).
    let pal = Palette {
        base: Color { r: srgb_decode(0.6), g: srgb_decode(0.3), b: srgb_decode(0.2), a: 0.8 },
        border_c: Color { r: srgb_decode(0.2), g: srgb_decode(0.8), b: srgb_decode(0.4), a: 1.0 },
        grad_top: Color { r: srgb_decode(0.9), g: srgb_decode(0.1), b: srgb_decode(0.1), a: 1.0 },
        grad_bot: Color { r: srgb_decode(0.1), g: srgb_decode(0.1), b: srgb_decode(0.9), a: 1.0 },
        shadow_c: Color { r: srgb_decode(0.8), g: srgb_decode(0.2), b: srgb_decode(0.2), a: 0.5 },
        child_c: Color { r: srgb_decode(0.3), g: srgb_decode(0.2), b: srgb_decode(0.1), a: 1.0 },
        double_b: ColorMatrix::brightness(2.0),
    };
    let inv = ColorMatrix::invert(1.0);

    for srgb in [false, true] {
        let mut rt = Runtime::new(pal, view, (200.0, 260.0), Env::new(true, 1.0));
        rt.set_srgb_blend(srgb);
        rt.frame(0.0);

        assert_eq!(
            rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer)).count(),
            0,
            "srgb={srgb}: color_matrix stays on zero-layer fast path"
        );

        let premul = |c: Color| if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) };
        let rect_at = |y: f32| {
            rt.instances
                .iter()
                .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.rect[1] - y).abs() < 1.0)
                .copied()
                .unwrap_or_else(|| panic!("missing rect at y={y} (srgb={srgb})"))
        };

        // 1. Grayscale fill + border.
        let r_grey = rect_at(0.0);
        let gm = ColorMatrix::grayscale(1.0);
        assert!(approx4(r_grey.fill, premul(gm.apply(pal.base)), 1e-4), "srgb={srgb} fill={:?}", r_grey.fill);
        assert!(approx4(r_grey.border, premul(gm.apply(pal.border_c)), 1e-4), "srgb={srgb} border={:?}", r_grey.border);

        // 2. Nested composition: child first, then parent.
        let r_nested = rect_at(40.0);
        let expected_nested = pal.double_b.then(inv).apply(pal.child_c);
        assert!(approx4(r_nested.fill, premul(expected_nested), 1e-4), "srgb={srgb} nested={:?}", r_nested.fill);
        assert!(approx(srgb_encode(expected_nested.r), 0.4, 1e-4));

        // 3. Same-node El::brightness runs before El::color_matrix.
        let r_bright_inv = rect_at(80.0);
        assert!(approx4(r_bright_inv.fill, premul(inv.apply(pal.child_c.brightness(2.0))), 1e-4));

        // 4. Vertical gradient stops transformed (`fill` = top, `uv` = bottom).
        let g_inst = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Gradient)).expect("gradient");
        let sm = ColorMatrix::sepia(1.0);
        assert!(approx4(g_inst.fill, premul(sm.apply(pal.grad_top)), 1e-4));
        assert!(approx4(g_inst.uv, premul(sm.apply(pal.grad_bot)), 1e-4));

        // 5. Radial gradient stops transformed (`fill` = c0, `border` = c1).
        let rad = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Radial)).expect("radial");
        let hm = ColorMatrix::hue_rotate(FRAC_PI_2);
        assert!(approx4(rad.fill, premul(hm.apply(pal.grad_top)), 1e-4));
        assert!(approx4(rad.border, premul(hm.apply(pal.grad_bot)), 1e-4));

        // 6. Shadow colour transformed.
        let sh = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Shadow)).expect("shadow");
        assert!(approx4(sh.fill, premul(gm.apply(pal.shadow_c)), 1e-4));
    }
}

#[test]
fn borderless_rect_does_not_materialize_border_on_alpha_offset_matrix() {
    fn view(m: &ColorMatrix, _: &mut Cx<ColorMatrix>) -> El {
        el().size(60.0, 60.0).child(el().size(40.0, 40.0).fill(Color::BLACK).color_matrix(*m))
    }
    let mut raw = ColorMatrix::IDENTITY.to_array();
    raw[4] = 1.0;
    raw[19] = 0.5;
    let m = ColorMatrix::from_array(raw);
    let mut rt = Runtime::new(m, view, (60.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("rect");
    assert_eq!(r.border, [0.0; 4], "unused transparent border slot stays clear");
}

#[test]
fn cpu_boot_pixels_match_color_matrix_filter_output() {
    struct Swatches {
        green: Color,
        coral: Color,
    }
    fn view(s: &Swatches, _: &mut Cx<Swatches>) -> El {
        col()
            .size(40.0, 80.0)
            .child(el().size(40.0, 40.0).fill(s.green).grayscale(1.0))
            .child(el().size(40.0, 40.0).fill(s.coral).invert(1.0))
    }
    let swatches = Swatches {
        green: Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 },
        coral: Color { r: srgb_decode(0.8), g: srgb_decode(0.2), b: srgb_decode(0.4), a: 1.0 },
    };
    let mut rt = Runtime::new(swatches, view, (40.0, 80.0), Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    let px = render_cpu(&rt, 40, 80);

    // Pure green under Rec. 709 grayscale: 0.7152 * 255 ≈ 182.
    let top = rgba_at(&px, 40, 20, 20);
    assert!((top[0] as i32 - 182).abs() <= 1 && top[0] == top[1] && top[1] == top[2], "top={top:?}");
    assert_eq!(top[3], 255);

    // Coral (204, 51, 102) inverted -> (51, 204, 153).
    let bot = rgba_at(&px, 40, 20, 60);
    assert!((bot[0] as i32 - 51).abs() <= 1, "bot={bot:?}");
    assert!((bot[1] as i32 - 204).abs() <= 1, "bot={bot:?}");
    assert!((bot[2] as i32 - 153).abs() <= 1, "bot={bot:?}");
    assert_eq!(bot[3], 255);
}

#[test]
fn scaled_paint_snapshot_and_versioned_shape_preserve_color_matrix() {
    struct St {
        base: Color,
        matrix: ColorMatrix,
        rev: Rc<Cell<u64>>,
    }
    fn view(st: &St, _: &mut Cx<St>) -> El {
        let base = st.base;
        let r_clone = Rc::clone(&st.rev);
        col()
            .size(120.0, 120.0)
            .color_matrix(st.matrix)
            .child(el().key("swatch").size(40.0, 40.0).fill(base))
            .child(text("hi").color(base))
            .child(
                el().key("chart")
                    .size(60.0, 20.0)
                    .shape_with_rev(Rc::clone(&st.rev), move |_, _, sh| {
                        sh.rect([0.0, 0.0, 10.0 + r_clone.get() as f32 * 5.0, 16.0], base)
                    }),
            )
    }

    let base = Color { r: srgb_decode(0.9), g: srgb_decode(0.2), b: srgb_decode(0.3), a: 1.0 };
    let matrix = ColorMatrix::sepia(0.8).then(ColorMatrix::contrast(1.15));
    let expected = matrix.apply(base);
    let rev = Rc::new(Cell::new(1u64));

    let mut rt = Runtime::new(
        St { base, matrix, rev: Rc::clone(&rev) },
        view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    enable_strict_keep(&mut rt);
    rt.set_srgb_blend(true);
    rt.frame(0.0);

    // Paint snapshot transforms Fill and Text commands in sRGB.
    let snap = rt.frame_snapshot(0.0).snapshot;
    let fill_color = snap
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Fill { key: Some(k), color, .. } if k.as_ref() == "swatch" => Some(*color),
            _ => None,
        })
        .expect("swatch fill command");
    assert!(approx4(
        [fill_color.r, fill_color.g, fill_color.b, fill_color.a],
        [expected.r, expected.g, expected.b, expected.a],
        1e-4,
    ));

    let text_color = snap
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Text(run) => Some(run.color),
            _ => None,
        })
        .expect("text command");
    assert!(approx4(
        [text_color.r, text_color.g, text_color.b, text_color.a],
        [expected.r, expected.g, expected.b, expected.a],
        1e-4,
    ));

    // Scaled paint pass inherits and applies the colour matrix.
    let scaled = rt.paint_at_scale(2.0).expect("paint_at_scale");
    let scaled_swatch = scaled
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.rect[2] - 80.0).abs() < 1.0)
        .expect("scaled swatch");
    assert!(approx4(scaled_swatch.fill, expected.premul_srgb(1.0), 1e-4));

    // Bumping the versioned shape rev splices re-filtered instances with 0 PaintKeep mismatches.
    rev.set(2);
    rt.frame(0.016);
    assert_no_keep_mismatches(&rt);
    let shape_rect = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.rect[2] - 20.0).abs() < 1.0)
        .expect("updated versioned shape rect");
    assert!(approx4(shape_rect.fill, expected.premul_srgb(1.0), 1e-4));
}

#[test]
fn ancestor_color_matrix_invalidates_cached_child_subtree() {
    struct CacheState {
        inv: bool,
        base: Color,
    }
    fn view(s: &CacheState, _: &mut Cx<CacheState>) -> El {
        let cached = el()
            .key("cached")
            .size(40.0, 40.0)
            .cache()
            .fill(s.base)
            .child(el().size(20.0, 20.0).fill(s.base));
        let parent = el().size(80.0, 80.0).child(cached);
        if s.inv { parent.invert(1.0) } else { parent }
    }

    let base = Color { r: srgb_decode(0.75), g: srgb_decode(0.25), b: srgb_decode(0.5), a: 1.0 };
    let mut rt = Runtime::new(CacheState { inv: false, base }, view, (80.0, 80.0), Env::new(true, 1.0));
    enable_strict_keep(&mut rt);
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    let layer_before = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0).expect("cache layer").uv.map(f32::to_bits);
    let rect_before = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("rect").fill;
    assert!(approx4(rect_before, base.premul_srgb(1.0), 1e-4));

    rt.update(|s, tx| {
        s.inv = true;
        tx.instant();
    });
    rt.frame(0.016);
    assert_no_keep_mismatches(&rt);
    let layer_after = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0).expect("cache layer").uv.map(f32::to_bits);
    let rect_after = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect)).expect("rect").fill;
    assert_ne!(layer_before, layer_after, "cached layer hash changes when ancestor color_matrix changes");
    assert!(approx4(rect_after, ColorMatrix::invert(1.0).apply(base).premul_srgb(1.0), 1e-4));
}

#[test]
fn color_matrix_opacity_keeps_offset_shadow_unbanded_while_alpha_preserving_matrix_bands() {
    let sh = Shadow { x: 0.0, y: -0.5, blur: 0.0, spread: 0.0, color: Color::WHITE.alpha(0.5), inset: false };

    // (a) Direct `ColorMatrix::opacity(0.5)` makes the black caster 50% translucent, exposing the
    // shadow underneath; the crisp offset shadow must stay unbanded and bleed visibly at center.
    let mut rt_direct = Runtime::new(
        sh,
        |&sh, _: &mut Cx<Shadow>| {
            el().size(240.0, 200.0).fill(Color::BLACK).child(
                el().absolute(30.0, 24.0)
                    .size(180.0, 150.0)
                    .radius(10.0)
                    .fill(Color::BLACK)
                    .box_shadow(sh)
                    .color_matrix(ColorMatrix::opacity(0.5)),
            )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_direct.frame(0.0);
    assert!(
        rt_direct.instances.iter().all(|i| !(i.kind() == Some(crate::render::Kind::Rect) && i.uv[2] < 0.0)),
        "ColorMatrix::opacity(0.5) must not band offset shadow under now-translucent caster",
    );
    let px = render_cpu(&rt_direct, 240, 200);
    let center_idx = (100 * 240 + 120) * 4;
    assert!(px[center_idx] > 0, "unbanded shadow must show through 50%-opacity filtered caster at center");

    // (b) Inherited `ColorMatrix::opacity(0.5)` from an ancestor disables banding identically.
    let mut rt_inherited = Runtime::new(
        sh,
        |&sh, _: &mut Cx<Shadow>| {
            el().size(240.0, 200.0).color_matrix(ColorMatrix::opacity(0.5)).child(
                el().absolute(30.0, 24.0)
                    .size(180.0, 150.0)
                    .radius(10.0)
                    .fill(Color::BLACK)
                    .box_shadow(sh),
            )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_inherited.frame(0.0);
    assert!(
        rt_inherited.instances.iter().all(|i| !(i.kind() == Some(crate::render::Kind::Rect) && i.uv[2] < 0.0)),
        "inherited ColorMatrix::opacity(0.5) must keep offset shadow unbanded",
    );

    // (c) Alpha-preserving `ColorMatrix::grayscale(1.0)` keeps caster opaque and still bands.
    let mut rt_gray = Runtime::new(
        sh,
        |&sh, _: &mut Cx<Shadow>| {
            el().size(240.0, 200.0).child(
                el().absolute(30.0, 24.0)
                    .size(180.0, 150.0)
                    .radius(10.0)
                    .fill(Color::BLACK)
                    .box_shadow(sh)
                    .color_matrix(ColorMatrix::grayscale(1.0)),
            )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_gray.frame(0.0);
    let banded = rt_gray.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.uv[2] < 0.0).count();
    assert_eq!(banded, 4, "alpha-preserving grayscale matrix must still band offset shadow");
}

#[test]
fn drop_shadow_applies_brightness_color_matrix_and_smart_invert() {
    fn vivid_color() -> Color {
        Color { r: srgb_decode(0.9), g: srgb_decode(0.2), b: srgb_decode(0.3), a: 0.8 }
    }

    #[derive(Clone, Copy)]
    struct FilterCase {
        inherit: bool,
        grayscale: f32,
        brightness: f32,
        invert: f32,
        show_drop: bool,
    }
    fn build(st: &FilterCase, _: &mut Cx<FilterCase>) -> El {
        let vivid = vivid_color();
        let box_sh = Shadow { x: 0.0, y: 6.0, blur: 8.0, spread: 0.0, color: vivid, inset: false };
        let mut card = el()
            .key("card")
            .absolute(20.0, 20.0)
            .size(80.0, 60.0)
            .fill(Color::WHITE)
            .box_shadow(box_sh);
        if st.show_drop {
            card = card.drop_shadow(0.0, 6.0, 8.0, vivid);
        }
        let apply = |mut e: El| {
            if st.grayscale > 0.0 { e = e.grayscale(st.grayscale); }
            if (st.brightness - 1.0).abs() > 1e-6 { e = e.brightness(st.brightness); }
            if st.invert > 0.0 { e = e.invert(st.invert); }
            e
        };
        let content = if st.inherit {
            apply(el().key("wrap").size(160.0, 120.0).child(card))
        } else {
            el().key("wrap").size(160.0, 120.0).child(apply(card))
        };
        el().size(160.0, 120.0).child(content)
    }
    fn inv_view(_: &(), _: &mut Cx<()>) -> El {
        let vivid = vivid_color();
        el().size(200.0, 120.0).child(
            el().key("exempt")
                .ignores_invert_colors(true)
                .size(200.0, 120.0)
                .child(
                    el().key("ds-exempt")
                        .absolute(10.0, 10.0)
                        .size(60.0, 60.0)
                        .fill(Color::WHITE)
                        .drop_shadow(0.0, 6.0, 8.0, vivid),
                )
                .child(
                    el().key("ds-cancel")
                        .ignores_invert_colors(false)
                        .absolute(100.0, 10.0)
                        .size(60.0, 60.0)
                        .fill(Color::WHITE)
                        .drop_shadow(0.0, 6.0, 8.0, vivid),
                ),
        )
    }

    // 1. Self & inherited grayscale(1.0), brightness(0.5), invert(1.0) in both sRGB and linear
    //    blend spaces match Kind::Shadow premul math and update state_hash / marker.uv.
    for srgb_blend in [true, false] {
        let base_st = FilterCase { inherit: false, grayscale: 0.0, brightness: 1.0, invert: 0.0, show_drop: true };
        let mut rt_base = Runtime::new(base_st, build, (160.0, 120.0), Env::new(true, 1.0));
        rt_base.set_srgb_blend(srgb_blend);
        rt_base.frame(0.0);
        let base_hash = rt_base.core().layer_drop_shadows()[0].state_hash;

        for (inherit, grayscale, brightness, invert) in [
            (false, 1.0, 1.0, 0.0),
            (true, 1.0, 1.0, 0.0),
            (false, 0.0, 0.5, 0.0),
            (true, 0.0, 0.5, 0.0),
            (false, 0.0, 1.0, 1.0),
            (true, 0.0, 1.0, 1.0),
            (true, 1.0, 0.5, 0.0),
        ] {
            let st = FilterCase { inherit, grayscale, brightness, invert, show_drop: true };
            let mut rt = Runtime::new(st, build, (160.0, 120.0), Env::new(true, 1.0));
            rt.set_srgb_blend(srgb_blend);
            rt.frame(0.0);
            let (ds_idx, ds_hash, ds_color) = {
                let ds = &rt.core().layer_drop_shadows()[0];
                (ds.layer_instance as usize, ds.state_hash, ds.shadows[0].color)
            };
            let marker = rt.instances[ds_idx];
            assert_eq!(marker.params[3], LAYER_DROP_SHADOW_PARAM);
            assert_eq!(marker.uv, pack_u64_f32(ds_hash));
            assert_ne!(ds_hash, base_hash, "filtered drop_shadow must update state_hash");
            let box_fill = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Shadow)).expect("Kind::Shadow").fill;
            assert!(
                approx4(ds_color, box_fill, 1e-4),
                "srgb={srgb_blend} inherit={inherit} g={grayscale} b={brightness} inv={invert}: drop_shadow {ds_color:?} != Kind::Shadow {box_fill:?}",
            );
            // Subtree capture & scaled subtree capture preserve in-subtree filters on drop_shadow.
            let cap_key = if inherit { "wrap" } else { "card" };
            let cap = rt.core_mut().prepare_subtree_capture(cap_key).expect("prepare_subtree_capture");
            assert!(approx4(cap.layer_drop_shadows[0].shadows[0].color, box_fill, 1e-4));
            let scaled = rt.paint_subtree_at_scale(cap_key, 2.0).expect("paint_subtree_at_scale");
            assert!(approx4(scaled.layer_drop_shadows[0].shadows[0].color, box_fill, 1e-4));
        }
    }

    // 2. Retreating drop_shadow inherits grayscale(1.0) + brightness(0.5) while fading out.
    let mut rt_ret = Runtime::new(
        FilterCase { inherit: true, grayscale: 1.0, brightness: 0.5, invert: 0.0, show_drop: true },
        build,
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_ret.set_srgb_blend(true);
    rt_ret.frame(0.0);
    let active_hash = rt_ret.core().layer_drop_shadows()[0].state_hash;
    rt_ret.update(|s, tx| { s.show_drop = false; tx.animated(); });
    rt_ret.frame(1.0 / 60.0);
    rt_ret.frame(1.0 / 60.0);
    let ret_ds = &rt_ret.core().layer_drop_shadows()[0];
    let rc = ret_ds.shadows[0].color;
    assert!(rc[3] > 0.0 && rc[3] < 0.8, "retreating drop_shadow fades alpha={}", rc[3]);
    assert!(approx(rc[0], rc[1], 1e-4) && approx(rc[1], rc[2], 1e-4), "retreating shadow is grayscale: {rc:?}");
    assert_ne!(ret_ds.state_hash, active_hash);
    assert_eq!(rt_ret.instances[ret_ds.layer_instance as usize].uv, pack_u64_f32(ret_ds.state_hash));

    // 3. system_invert_colors + ignores_invert_colors(true) pre-inverts drop_shadow, while nested
    //    ignores_invert_colors(false) cancels back to the original colour.
    let vivid = vivid_color();
    let mut rt_inv = Runtime::new((), inv_view, (200.0, 120.0), Env::new(true, 1.0));
    rt_inv.set_srgb_blend(true);
    rt_inv.frame(0.0);
    let off_draws = rt_inv.core().layer_drop_shadows().to_vec();
    rt_inv.set_invert_colors(true);
    rt_inv.frame(1.0 / 60.0);
    let on_draws = rt_inv.core().layer_drop_shadows();
    let expected_inv = ColorMatrix::invert(1.0).apply_premul(vivid.premul_srgb(1.0), true);
    assert!(approx4(on_draws[0].shadows[0].color, expected_inv, 1e-4), "Smart Invert exempt drop_shadow pre-inverts");
    assert_ne!(on_draws[0].state_hash, off_draws[0].state_hash);
    assert_eq!(rt_inv.instances[on_draws[0].layer_instance as usize].uv, pack_u64_f32(on_draws[0].state_hash));
    assert!(approx4(on_draws[1].shadows[0].color, vivid.premul_srgb(1.0), 1e-4), "ignores_invert_colors(false) cancels Smart Invert");
    assert_eq!(on_draws[1].state_hash, off_draws[1].state_hash);
}
