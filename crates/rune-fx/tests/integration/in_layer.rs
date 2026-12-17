//! An effect drawn by a Rune compositor at an effect slot: inside a faded, rounded layer, in
//! either blend mode, through one renderer serving the frame target and the layer's target.

use std::sync::{Arc, Mutex};

use rune::color::{hex, srgb_decode, srgb_encode};
use rune::compose::{Compositor, Frame};
use rune::render::{EffectPhase, EffectSite, Gpu, KIND_EFFECT};
use rune::{App, AppSpec, Cx, El, effect, el};
use rune_fx::*;

struct Dusk {
    fx: Option<FxRenderer>,
    formats: Arc<Mutex<Vec<(rune_gpu::TextureFormat, bool)>>>,
    effect: fn(u32) -> Fx,
}

fn dusk() -> Fx {
    Fx::fill(MeshGradientParams::dusk())
}

fn glow(occlusion: f32) -> Fx {
    Fx::glow(GlowParams { radius: 12.0, occlusion, ..Default::default() })
}

impl Compositor<()> for Dusk {
    fn render(&mut self, f: &mut Frame<'_, ()>) {
        let (device, queue, size) = (f.device, f.queue, f.size);
        let marks = f.rt.marks();
        let slots: Vec<(u32, rune::render::Instance, u32)> = f.rt.instances().iter().enumerate()
            .filter(|(_, i)| i.params[1] == KIND_EFFECT)
            .map(|(n, i)| (n as u32, *i, marks.get(n).copied().unwrap_or(1)))
            .collect();
        let layers: Vec<FxLayer> = slots.iter()
            .map(|(_, i, m)| {
                let k = i.params[3];
                let [x, y, w, h] = i.rect.map(|v| v / k);
                let r = i.radii.iter().fold(0.0f32, |a, v| a.max(v.abs())) / k;
                (self.effect)(*m).on(Shape::rounded(x, y, w, h, r)).at(1.0).opacity(i.fill[3])
            }).collect();
        let fx = self.fx.get_or_insert_with(|| FxRenderer::new(device, f.format, FxOptions::default()));
        fx.set_srgb_blend(f.srgb_blend());
        fx.add_format(device, f.ui.layer_format());
        let placements: Vec<_> = slots.iter().map(|(_, i, _)| FxSlot::default().scale(i.params[3]).clip(i.clip, i.fade)).collect();
        fx.prepare_with_slots(device, queue, &FxFrame { viewport: [size.0, size.1], scale: 1.0, layers: &layers, backdrop: None, sources: &[] }, &placements);
        let clear = f.rt.clear_color();
        f.prepare_ui();
        let formats = &self.formats;
        f.ui.draw_with_backdrop(f.encoder, f.target, clear, &mut |phase, s: &EffectSite<'_>| match phase {
            EffectPhase::Backdrop(enc) => {
                if let (Some(bd), Some(k)) = (s.backdrop, slots.iter().position(|(at, _, _)| *at == s.index)) {
                    fx.blur_backdrop(device, queue, enc, bd, k);
                }
            }
            EffectPhase::Draw(pass) => {
                let mut seen = formats.lock().unwrap();
                let entry = (s.format, s.in_layer);
                if !seen.contains(&entry) { seen.push(entry); }
                if let Some(k) = slots.iter().position(|(at, _, _)| *at == s.index) {
                    assert_eq!(s.scale, slots[k].1.params[3]);
                    fx.draw_layer_in(pass, s.format, s.origin, k);
                }
            }
        });
    }
}

fn snap(name: &'static str, view: fn(&(), &mut Cx<()>) -> El, srgb: bool, formats: Arc<Mutex<Vec<(rune_gpu::TextureFormat, bool)>>>) -> (u32, Vec<u8>) {
    snap_with(name, view, srgb, formats, 1, dusk)
}

fn snap_at(name: &'static str, view: fn(&(), &mut Cx<()>) -> El, srgb: bool, formats: Arc<Mutex<Vec<(rune_gpu::TextureFormat, bool)>>>, scale: u32) -> (u32, Vec<u8>) {
    snap_with(name, view, srgb, formats, scale, dusk)
}

fn snap_with(name: &'static str, view: fn(&(), &mut Cx<()>) -> El, srgb: bool, formats: Arc<Mutex<Vec<(rune_gpu::TextureFormat, bool)>>>, scale: u32, effect: fn() -> Fx) -> (u32, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("rune-fx-layer-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("snap.png");
    thread_local! { static EFFECT: std::cell::Cell<fn() -> Fx> = const { std::cell::Cell::new(dusk) }; }
    EFFECT.set(effect);
    App::new(AppSpec::new(name, (96.0, 96.0), || (), view))
        .compositor(Dusk { fx: None, formats, effect: |_| EFFECT.get()() })
        .srgb_blend(srgb)
        .args(["--snap".to_string(), path.to_str().unwrap().to_string(), "--scale".to_string(), scale.to_string()])
        .try_run()
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let decoded = rune_codecs::png::decode_rgba8(&bytes, rune_codecs::DecodeLimits::default()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    (decoded.info.width, decoded.pixels)
}

fn px(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 3] {
    let at = ((y * width + x) * 4) as usize;
    [rgba[at], rgba[at + 1], rgba[at + 2]]
}

fn background() -> El {
    el().size(96.0, 96.0).fill(hex("#202020").unwrap())
}

fn plain(_: &(), _: &mut Cx<()>) -> El {
    background().child(effect(1).absolute(16.0, 16.0).size(64.0, 64.0))
}

fn faded_rounded(_: &(), _: &mut Cx<()>) -> El {
    background().child(
        el().size(64.0, 64.0).absolute(16.0, 16.0).opacity(0.5).clip_rounded(24.0)
            .child(effect(1).absolute(0.0, 0.0).size(64.0, 64.0))
            .child(el().absolute(48.0, 48.0).size(8.0, 8.0).fill(hex("#0000ff").unwrap())),
    )
}

#[test]
fn fill_in_a_faded_rounded_layer_matches_the_plain_fill_faded() {
    if !Gpu::test_adapter_available() { return; }
    for srgb in [false, true] {
        let (w, plain) = snap("plain", plain, srgb, Arc::default());
        let formats = Arc::default();
        let (_, layered) = snap("layer", faded_rounded, srgb, Arc::clone(&formats));
        let bg = 32.0 / 255.0;
        for (x, y) in [(40, 40), (60, 30)] {
            let fill = px(&plain, w, x, y);
            let want: [u8; 3] = std::array::from_fn(|c| {
                let f = fill[c] as f32 / 255.0;
                let v = if srgb { 0.5 * f + 0.5 * bg } else { srgb_encode(0.5 * srgb_decode(f) + 0.5 * srgb_decode(bg)) };
                (v * 255.0).round() as u8
            });
            let got = px(&layered, w, x, y);
            assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 4), "srgb {srgb} at ({x}, {y}): got {got:?}, want {want:?}");
        }
        let corner = px(&layered, w, 17, 17);
        assert!(corner.iter().all(|c| c.abs_diff(32) <= 2), "corner is clipped away: {corner:?}");
        let want_fmt = if srgb { rune_gpu::TextureFormat::Rgba8Unorm } else { rune_gpu::TextureFormat::Rgba8UnormSrgb };
        assert_eq!(formats.lock().unwrap().as_slice(), [(want_fmt, true)]);
    }
}

#[test]
fn fills_match_across_blend_modes_when_opaque() {
    if !Gpu::test_adapter_available() { return; }
    let (_, linear) = snap("lin", plain, false, Arc::default());
    let (_, gamma) = snap("gam", plain, true, Arc::default());
    let worst = linear.iter().zip(&gamma).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 3, "modes differ by {worst}");
}

fn glow_on_black(_: &(), _: &mut Cx<()>) -> El {
    el().size(96.0, 96.0).fill(hex("#000000").unwrap()).child(effect(1).absolute(32.0, 32.0).size(32.0, 32.0))
}

/// A glow's light is premultiplied colour past its occlusion alpha. In a gamma-blended frame a
/// faint occlusion must barely change it, not encode the light as a straight colour many times
/// full scale and all but black it out.
#[test]
fn faint_occlusion_keeps_the_glow_lit_in_gamma_blend() {
    if !Gpu::test_adapter_available() { return; }
    let (w, clear) = snap_with("glow-clear", glow_on_black, true, Arc::default(), 1, || glow(0.0));
    let (_, faint) = snap_with("glow-faint", glow_on_black, true, Arc::default(), 1, || glow(0.002));
    let mut lit = 0;
    for (x, y) in [(28, 48), (24, 48), (48, 27), (48, 22), (68, 48), (28, 28)] {
        let (a, b) = (px(&clear, w, x, y), px(&faint, w, x, y));
        lit += a.iter().any(|c| *c > 24) as u32;
        assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 6), "({x}, {y}): clear {a:?}, faint {b:?}");
    }
    assert!(lit >= 3, "the glow should light the samples");
}

fn grain_on_grey(_: &(), _: &mut Cx<()>) -> El {
    el().size(96.0, 96.0).fill(hex("#808080").unwrap()).child(effect(1).absolute(0.0, 0.0).size(96.0, 96.0))
}

/// Grain is texture: over mid-grey it must lighten and darken by the same amount, and leave the
/// mean where it was, in either blend mode.
#[test]
fn grain_is_symmetric_in_both_blend_modes() {
    if !Gpu::test_adapter_available() { return; }
    for srgb in [false, true] {
        // Use 0.30 rather than 0.06: in linear blend over #808080 (linear 0.2159), TPDF grain at
        // 0.06 darkens by only ~1.18 sRGB levels on average (max 4), so a +0.17 ULP sRGB
        // round-trip bias (within Vulkan's 0.6 ULP limit, seen on Mesa lavapipe) trips 20%.
        let (w, img) = snap_with("grain", grain_on_grey, srgb, Arc::default(), 1, || {
            Fx::grain(GrainParams { amount: 0.30, ..Default::default() })
        });
        let (_, base) = snap_with("grain-base", grain_on_grey, srgb, Arc::default(), 1, || {
            Fx::grain(GrainParams { amount: 0.0, ..Default::default() })
        });
        // Blending happens in linear light when `srgb` is off, so compare in the space the
        // frame blends in; the grain moves each pixel toward white or black by the same fraction.
        let space = |v: u8| if srgb { v as f64 / 255.0 } else { srgb_decode(v as f32 / 255.0) as f64 };
        let (mut up, mut down, mut raw, mut n) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for y in 0..96 {
            for x in 0..w.min(96) {
                let (v, b) = (px(&img, w, x, y)[0], px(&base, w, x, y)[0]);
                let (vs, bs) = (space(v), space(b));
                if vs > bs { up += (vs - bs) / (1.0 - bs) } else { down += (bs - vs) / bs }
                raw += v as f64 - b as f64;
                n += 1.0;
            }
        }
        let (up, down, raw) = (up / n, down / n, raw / n);
        eprintln!("srgb {srgb}: mean fraction toward white {up:.4}, toward black {down:.4}, mean shift {raw:.3}/255");
        assert!(up > 0.005 && down > 0.005, "srgb {srgb}: grain should show, up {up} down {down}");
        // Within 20%: NVIDIA quantizes the 8-bit source before the blend, which pulls odd grain steps half a
        // level down and leaves the two sides about 17% apart (a float blend leaves under 2%). The mean
        // shift below still holds the picture where it was.
        assert!((up - down).abs() <= 0.2 * (up + down) / 2.0, "srgb {srgb}: toward white {up}, toward black {down}");
        if srgb {
            assert!(raw.abs() <= 1.0, "srgb {srgb}: mean shifts by {raw:.2}/255");
        }
    }
}

fn zoomed_slot(_: &(), _: &mut Cx<()>) -> El {
    background().child(
        el().absolute(32.0, 32.0).size(32.0, 32.0).live_scale(&rune::Live::new(2.0))
            .child(effect(1).size(32.0, 32.0).radius(8.0)),
    )
}

fn unzoomed_double(_: &(), _: &mut Cx<()>) -> El {
    background().child(effect(1).absolute(16.0, 16.0).size(64.0, 64.0).radius(16.0))
}

#[test]
fn slot_scale_scales_effect_lengths_and_radii_without_bleed() {
    if !Gpu::test_adapter_available() { return; }
    let ring6 = || Fx::fill(FillParams::from(MeshGradientParams::dusk()).border(6.0));
    let ring12 = || Fx::fill(FillParams::from(MeshGradientParams::dusk()).border(12.0));
    let (w, zoomed) = snap_with("zoomed-ring", zoomed_slot, false, Arc::default(), 1, ring6);
    let (_, direct) = snap_with("direct-ring", unzoomed_double, false, Arc::default(), 1, ring12);
    // The 6pt border at 2x live_scale is 12px wide (x = 16..28); x = 22 is inside the ring,
    // x = 48 is the hollow centre.
    assert!(px(&zoomed, w, 22, 48).iter().any(|&c| c > 45), "ring is lit at 12px width");
    assert!(px(&zoomed, w, 48, 48).iter().all(|&c| c.abs_diff(32) <= 2), "centre is hollow");
    let worst = zoomed.iter().zip(&direct).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 3, "zoomed slot and 2x direct ring differ by {worst}");
}

fn rounded_scroll(_: &(), _: &mut Cx<()>) -> El {
    background().child(
        el().scroll(rune::ScrollSpec { stick_bottom: false }).size(64.0, 64.0).absolute(16.0, 16.0)
            .clip_rounded(24.0).clip_fade(0.0, 0.0, 0.0, 16.0)
            .child(el().size(64.0, 96.0).child(effect(1).size(64.0, 64.0))),
    )
}

#[test]
fn fill_under_a_rounded_scroll_container_clips_without_a_layer() {
    if !Gpu::test_adapter_available() { return; }
    for srgb in [false, true] {
        let formats = Arc::default();
        let (w, plain_img) = snap("scroll-plain", plain, srgb, Arc::default());
        let (_, clipped) = snap("scroll-clipped", rounded_scroll, srgb, Arc::clone(&formats));
        let seen = formats.lock().unwrap().clone();
        assert!(seen.iter().all(|(_, in_layer)| !in_layer), "must not allocate an isolated layer: {seen:?}");
        // Rounded top-left corner at (17, 17) is outside the 24px radius and cut to the #202020 background.
        let corner = px(&clipped, w, 17, 17);
        assert!(corner.iter().all(|c| c.abs_diff(32) <= 2), "srgb {srgb} corner is clipped away: {corner:?}");
        // Straight top edge (48, 17) and centre (48, 48) match the unclipped fill.
        for (x, y) in [(48, 17), (48, 48)] {
            let got = px(&clipped, w, x, y);
            let want = px(&plain_img, w, x, y);
            assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2), "srgb {srgb} at ({x}, {y}): got {got:?}, want {want:?}");
        }
        // Soft bottom edge (y = 64..80, 16px fade): at y = 72 coverage is ~0.5, between background and fill.
        let mid_fade = px(&clipped, w, 48, 72);
        let full = px(&plain_img, w, 48, 72);
        assert!(mid_fade.iter().zip(full).any(|(m, f)| *m < f.saturating_sub(15)), "srgb {srgb} soft edge fades toward background: {mid_fade:?} vs {full:?}");
        assert!(mid_fade.iter().any(|&c| c > 40), "srgb {srgb} soft edge is not hard-cut at y = 72: {mid_fade:?}");
    }
}

fn snap_by_mark(name: &'static str, view: fn(&(), &mut Cx<()>) -> El, srgb: bool, formats: Arc<Mutex<Vec<(rune_gpu::TextureFormat, bool)>>>, effect: fn(u32) -> Fx) -> (u32, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("rune-fx-layer-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("snap.png");
    App::new(AppSpec::new(name, (96.0, 96.0), || (), view))
        .compositor(Dusk { fx: None, formats, effect })
        .srgb_blend(srgb)
        .args(["--snap".to_string(), path.to_str().unwrap().to_string(), "--scale".to_string(), "1".to_string()])
        .try_run()
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let decoded = rune_codecs::png::decode_rgba8(&bytes, rune_codecs::DecodeLimits::default()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    (decoded.info.width, decoded.pixels)
}

fn single_glass_scene(_: &(), _: &mut Cx<()>) -> El {
    background()
        .child(el().absolute(0.0, 0.0).size(48.0, 96.0).fill(hex("#00e5ff").unwrap()))
        .child(effect(1).effect_backdrop(true).absolute(16.0, 16.0).size(64.0, 64.0))
}

fn stacked_glass_scene(_: &(), _: &mut Cx<()>) -> El {
    background()
        .child(el().absolute(0.0, 0.0).size(48.0, 96.0).fill(hex("#00e5ff").unwrap()))
        .child(effect(1).effect_backdrop(true).absolute(16.0, 16.0).size(64.0, 64.0))
        .child(el().absolute(40.0, 32.0).size(16.0, 32.0).fill(hex("#ff2040").unwrap()))
        .child(effect(2).effect_backdrop(true).absolute(24.0, 24.0).size(56.0, 48.0))
        .child(el().absolute(68.0, 60.0).size(10.0, 10.0).fill(hex("#00ff00").unwrap()))
}

fn frosted_glass_fx(mark: u32) -> Fx {
    match mark {
        1 => Fx::lens(LensParams { frost: 0.85, depth: 0.0, magnification: 1.0, shadow: 0.0, rim: 0.0, ..Default::default() }),
        _ => Fx::fill(FlutedGlassParams { frost: 0.85, refraction: 0.0, dispersion: 0.0, highlight: 0.0, ..FlutedGlassParams::frosted() }),
    }
}

#[test]
fn backdrop_slots_blur_background_and_stack_glass_over_glass_in_painter_order() {
    if !Gpu::test_adapter_available() { return; }
    let (w, one) = snap_by_mark("one-glass", single_glass_scene, false, Arc::default(), frosted_glass_fx);
    // At (54, 48), just to the right of the x=48 cyan stripe, frosted glass 1 blurs cyan into the dark half.
    let p_one = px(&one, w, 54, 48);
    assert!(p_one[1] > 60 && p_one[2] > 70, "glass 1 blurs cyan across the x=48 edge: {p_one:?}");

    let (_, stacked) = snap_by_mark("stacked-glass", stacked_glass_scene, false, Arc::default(), frosted_glass_fx);
    // At (60, 48), to the right of the red bar (x=40..56) drawn between glass 1 and glass 2,
    // glass 2 blurs both glass 1's cyan and the intermediate red bar, raising the red channel over `one`.
    let p_two = px(&stacked, w, 60, 48);
    let p_one_60 = px(&one, w, 60, 48);
    assert!(p_two[0] > p_one_60[0] + 15, "glass 2 sees the intermediate red bar and glass 1: {p_two:?} vs {p_one_60:?}");
    // The green badge at (72, 64) is drawn after glass 2, so it stays sharp green on top.
    let badge = px(&stacked, w, 72, 64);
    assert!(badge[0] < 10 && badge[1] > 245 && badge[2] < 10, "later content stays sharp on top of glass 2: {badge:?}");
}

fn layered_glass_scene(_: &(), _: &mut Cx<()>) -> El {
    background().child(
        el().absolute(16.0, 16.0).size(64.0, 64.0).opacity(0.5)
            .child(el().absolute(0.0, 0.0).size(32.0, 64.0).fill(hex("#00e5ff").unwrap()))
            .child(effect(1).effect_backdrop(true).absolute(0.0, 0.0).size(64.0, 64.0)),
    )
}

fn moved_nested_scene(slot: bool) -> El {
    let mut card = el().size(72.0, 72.0).opacity(0.6)
        .live_offset(&rune::Live::new([-4.25, -3.75]))
        .fill(hex("#804020").unwrap())
        .child(el().absolute(24.0, 0.0).size(8.0, 72.0).fill(hex("#00e5ff").unwrap()));
    if slot { card = card.child(effect(1).effect_backdrop(true).absolute(0.0, 0.0).size(72.0, 72.0)); }
    background().child(el().absolute(8.25, 8.75).size(72.0, 72.0).scale(1.125).opacity(0.8)
        .scroll(rune::ScrollSpec { stick_bottom: true })
        .child(el().size(72.0, 140.0).child(card.absolute(0.0, 68.0))))
}

#[test]
fn backdrop_origin_tracks_fractional_scale_scroll_live_offset_and_nested_layers() {
    if !Gpu::test_adapter_available() { return; }
    for srgb in [false, true] {
        let (w, base) = snap_with("moved-base", |_, _| moved_nested_scene(false), srgb, Arc::default(), 2,
            || Fx::distort(DistortParams::chroma_split([1e-6, 0.0])));
        let (_, slot) = snap_with("moved-slot", |_, _| moved_nested_scene(true), srgb, Arc::default(), 2,
            || Fx::distort(DistortParams::chroma_split([1e-6, 0.0])));
        // An effectively zero offset (nonzero to avoid idle culling) reproduces the contents before the
        // two layer opacities composite, including the stripe's window-space position.
        for y in [40, 72, 104] {
            for x in [24, 48, 56, 64, 88, 120] {
                let got = px(&slot, w, x, y);
                let want = px(&base, w, x, y);
                assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3),
                    "srgb={srgb} ({x},{y}): {got:?} != {want:?}");
            }
        }
    }
}

fn edge_scene(slot: bool) -> El {
    let mut card = el().absolute(-8.25, -9.75).size(112.0, 112.0).opacity(0.6).blur(3.0).scale(1.125)
        .fill(hex("#804020").unwrap())
        .child(el().absolute(40.0, 0.0).size(8.0, 112.0).fill(hex("#00e5ff").unwrap()));
    if slot { card = card.child(effect(1).effect_backdrop(true).absolute(0.0, 0.0).size(112.0, 112.0)); }
    background().child(card)
}

#[test]
fn negative_layer_origins_copy_the_visible_region_at_all_window_edges() {
    if !Gpu::test_adapter_available() { return; }
    for srgb in [false, true] {
        let (w, base) = snap_with("edge-base", |_, _| edge_scene(false), srgb, Arc::default(), 2,
            || Fx::distort(DistortParams::chroma_split([1e-6, 0.0])));
        let (_, slot) = snap_with("edge-slot", |_, _| edge_scene(true), srgb, Arc::default(), 2,
            || Fx::distort(DistortParams::chroma_split([1e-6, 0.0])));
        for y in [0, 1, 4, 64, 187, 190, 191] {
            for x in [0, 1, 4, 64, 187, 190, 191] {
                let got = px(&slot, w, x, y);
                let want = px(&base, w, x, y);
                assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3),
                    "srgb={srgb} ({x},{y}): {got:?} != {want:?}");
            }
        }
    }
}

#[test]
fn backdrop_slot_in_an_isolated_layer_reads_and_blurs_that_layers_target() {
    if !Gpu::test_adapter_available() { return; }
    let formats = Arc::default();
    let (w, img) = snap_by_mark("layer-glass", layered_glass_scene, false, Arc::clone(&formats), frosted_glass_fx);
    let seen = formats.lock().unwrap().clone();
    assert!(seen.contains(&(rune_gpu::TextureFormat::Rgba8UnormSrgb, true)), "isolated linear layer uses Rgba8UnormSrgb: {seen:?}");
    // Inside the isolated layer, the cyan stripe covers x = 16..48. At (52, 48) (right half of the
    // layer, where nothing was drawn before the slot), the frosted lens blurs the layer's cyan stripe
    // into the right half, and the layer composites at 0.5 opacity over #202020.
    let blurred_right = px(&img, w, 52, 48);
    assert!(blurred_right[1] > 45 && blurred_right[2] > 50, "layer backdrop slot blurs the layer's stripe: {blurred_right:?}");
    // Inside the cyan stripe at (24, 48), the 0.5-opacity layer is dimmer than full #00e5ff.
    let faded_left = px(&img, w, 24, 48);
    assert!(faded_left[2] > 100 && faded_left[2] < 220, "isolated layer composites at 0.5 opacity: {faded_left:?}");
}

fn midtone_glass_scene(_: &(), _: &mut Cx<()>) -> El {
    background()
        .child(el().absolute(8.0, 8.0).size(80.0, 80.0).fill(hex("#804020").unwrap()))
        .child(effect(1).effect_backdrop(true).absolute(16.0, 16.0).size(20.0, 64.0))
        .child(effect(2).effect_backdrop(true).absolute(36.0, 16.0).size(20.0, 64.0))
        .child(effect(3).effect_backdrop(true).absolute(56.0, 16.0).size(24.0, 64.0))
}

fn midtone_layered_glass_scene(_: &(), _: &mut Cx<()>) -> El {
    background().child(
        el().absolute(8.0, 8.0).size(80.0, 80.0).opacity(0.85)
            .child(el().absolute(0.0, 0.0).size(80.0, 80.0).fill(hex("#804020").unwrap()))
            .child(effect(1).effect_backdrop(true).absolute(8.0, 8.0).size(20.0, 64.0))
            .child(effect(2).effect_backdrop(true).absolute(28.0, 8.0).size(20.0, 64.0))
            .child(effect(3).effect_backdrop(true).absolute(48.0, 8.0).size(24.0, 64.0)),
    )
}

fn identity_glass_and_dither_fx(mark: u32) -> Fx {
    match mark {
        1 => Fx::fill(FlutedGlassParams { refraction: 0.0, frost: 0.0, dispersion: 0.0, highlight: 0.0, tint_amount: 0.0, ..FlutedGlassParams::reeded() }),
        2 => Fx::fill(FlutedGlassParams { refraction: 0.0, frost: 0.6, dispersion: 0.0, highlight: 0.0, tint_amount: 0.0, ..FlutedGlassParams::reeded() }),
        _ => Fx::fill(DitherParams::backdrop()),
    }
}

#[test]
fn srgb_blend_decodes_backdrop_without_double_encoding_on_frame_and_layer_targets() {
    if !Gpu::test_adapter_available() { return; }
    let (w, lin) = snap_by_mark("srgb-bd-lin", midtone_glass_scene, false, Arc::default(), identity_glass_and_dither_fx);
    let (_, gam) = snap_by_mark("srgb-bd-gam", midtone_glass_scene, true, Arc::default(), identity_glass_and_dither_fx);
    // At (24, 48), inside clear glass over #804020 (128, 64, 32), neither mode washes out to
    // double-encoded sRGB (~188, 137, 99): both stay at the #804020 midtone.
    let p_clear_lin = px(&lin, w, 24, 48);
    let p_clear_gam = px(&gam, w, 24, 48);
    assert!(p_clear_lin[0].abs_diff(128) <= 3 && p_clear_lin[1].abs_diff(64) <= 3 && p_clear_lin[2].abs_diff(32) <= 3, "linear clear glass preserves #804020: {p_clear_lin:?}");
    assert!(p_clear_gam[0].abs_diff(128) <= 3 && p_clear_gam[1].abs_diff(64) <= 3 && p_clear_gam[2].abs_diff(32) <= 3, "srgb_blend clear glass is not double-encoded: {p_clear_gam:?}");

    // At (46, 48), inside frosted glass (which samples the blur pyramid `bdb`), `srgb_blend`
    // matches linear within 3 LSB instead of washing out by ~60 LSB.
    let p_frost_lin = px(&lin, w, 46, 48);
    let p_frost_gam = px(&gam, w, 46, 48);
    for c in 0..3 {
        assert!(p_frost_lin[c].abs_diff(p_frost_gam[c]) <= 3, "frosted glass matches across blend modes: lin {p_frost_lin:?} vs gam {p_frost_gam:?}");
    }

    // Across the backdrop-dithered strip (x = 60..76, y = 24..72), perceptual tone input matches
    // between linear and srgb_blend frames.
    let dither_diff: u32 = (24..72)
        .flat_map(|y| (60..76).map(move |x| (x, y)))
        .map(|(x, y)| {
            let (a, b) = (px(&lin, w, x, y), px(&gam, w, x, y));
            a[0].abs_diff(b[0]) as u32 + a[1].abs_diff(b[1]) as u32 + a[2].abs_diff(b[2]) as u32
        })
        .max()
        .unwrap();
    assert!(dither_diff <= 6, "backdrop dither tone matches between linear and srgb_blend (max channel sum diff {dither_diff})");

    // Inside an Rgba16Float isolated layer in srgb_blend mode, the backdrop is also sRGB-encoded
    // premultiplied and must not be double-encoded before the layer composites.
    let (w, layer_gam) = snap_by_mark("srgb-bd-layer", midtone_layered_glass_scene, true, Arc::default(), identity_glass_and_dither_fx);
    let outside_slot = px(&layer_gam, w, 12, 12);
    let inside_clear_glass = px(&layer_gam, w, 24, 48);
    let inside_frost_glass = px(&layer_gam, w, 46, 48);
    for c in 0..3 {
        assert!(
            inside_clear_glass[c].abs_diff(outside_slot[c]) <= 3,
            "Rgba16Float layer clear glass in srgb_blend matches surrounding layer fill ({inside_clear_glass:?} vs {outside_slot:?})"
        );
    }
    assert!(inside_frost_glass[0] < 135 && inside_frost_glass[1] < 70, "Rgba16Float layer frosted glass is not washed out: {inside_frost_glass:?}");
}

fn plastic(roughness: f32) -> Fx {
    Fx::fill(PlasticParams { color: rgb(0xffd60a), roughness, ..PlasticParams::glossy() })
}

/// Plastic is opaque coverage with its highlight inside it, so it looks the same in either blend
/// mode, and faded it blends like any other fill, at every roughness.
#[test]
fn plastic_matches_across_blend_modes() {
    if !Gpu::test_adapter_available() { return; }
    let looks: [(f32, fn() -> Fx); 3] = [(0.05, || plastic(0.05)), (0.45, || plastic(0.45)), (1.0, || plastic(1.0))];
    for (roughness, look) in looks {
        let (w, linear) = snap_with("plastic-lin", plain, false, Arc::default(), 1, look);
        let (_, gamma) = snap_with("plastic-gam", plain, true, Arc::default(), 1, look);
        let worst = linear.iter().zip(&gamma).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 3, "roughness {roughness}: modes differ by {worst}");
        for srgb in [false, true] {
            let opaque = if srgb { &gamma } else { &linear };
            let (_, faded) = snap_with("plastic-faded", faded_rounded, srgb, Arc::default(), 1, look);
            let bg = 32.0 / 255.0;
            for (x, y) in [(40, 40), (30, 22), (60, 30), (48, 66)] {
                let fill = px(opaque, w, x, y);
                let want: [u8; 3] = std::array::from_fn(|c| {
                    let f = fill[c] as f32 / 255.0;
                    let v = if srgb { 0.5 * f + 0.5 * bg } else { srgb_encode(0.5 * srgb_decode(f) + 0.5 * srgb_decode(bg)) };
                    (v * 255.0).round() as u8
                });
                let got = px(&faded, w, x, y);
                assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 4), "roughness {roughness} srgb {srgb} at ({x}, {y}): got {got:?}, want {want:?}");
            }
        }
    }
}

#[test]
fn fx_blend_modes_over_cream_paper_and_fallback_without_backdrop() {
    use rune::render::Offscreen;

    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (96u32, 96u32);
    let warm_glow = || {
        Fx::glow(GlowParams {
            color: rgb(0xc85a14),
            core: rgb(0xe88c28),
            radius: 10.0,
            reach: 2.5,
            intensity: 1.15,
            inner: 0.8,
            hot: 0.35,
            ..Default::default()
        })
        .on(Shape::rounded(32.0, 32.0, 32.0, 32.0, 10.0))
        .at(0.5)
    };

    for srgb in [false, true] {
        let format = if srgb {
            rune_gpu::TextureFormat::Rgba8Unorm
        } else {
            rune_gpu::TextureFormat::Rgba8UnormSrgb
        };
        let mut fx = FxRenderer::new(&gpu.device, format, FxOptions::default());
        fx.set_srgb_blend(srgb);

        // Cream paper (#FAF7F2) in the target's clear encoding.
        let cream_srgb = [0xfa as f32 / 255.0, 0xf7 as f32 / 255.0, 0xf2 as f32 / 255.0];
        let cream_lin = cream_srgb.map(srgb_decode);
        let clear = if srgb {
            rune_gpu::Color { r: cream_srgb[0] as f64, g: cream_srgb[1] as f64, b: cream_srgb[2] as f64, a: 1.0 }
        } else {
            rune_gpu::Color { r: cream_lin[0] as f64, g: cream_lin[1] as f64, b: cream_lin[2] as f64, a: 1.0 }
        };

        let backdrop_tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("cream backdrop"),
            size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let backdrop_view = backdrop_tex.create_view(&Default::default());
        {
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            let _ = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &backdrop_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(clear), store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            gpu.queue.submit([enc.finish()]);
        }

        let render_mode = |fx: &mut FxRenderer, mode: FxBlend, with_backdrop: bool| -> Vec<u8> {
            let target = Offscreen::with_format(&gpu.device, w, h, format);
            let layers = [warm_glow()];
            let slots = [FxSlot::default().blend(mode).backdrop_srgb(srgb)];
            let stats = fx.prepare_with_slots(
                &gpu.device,
                &gpu.queue,
                &FxFrame {
                    viewport: [w, h],
                    scale: 1.0,
                    layers: &layers,
                    backdrop: with_backdrop.then_some(&backdrop_view),
                    sources: &[],
                },
                &slots,
            );
            assert_eq!(stats.needs_backdrop, mode.needs_backdrop());
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &target.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(clear), store: rune_gpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                fx.draw_layer(&mut pass, 0);
            }
            target.copy(&mut enc);
            gpu.queue.submit([enc.finish()]);
            target.read(&gpu.device)
        };

        let normal = render_mode(&mut fx, FxBlend::Normal, true);
        let multiply = render_mode(&mut fx, FxBlend::Multiply, true);
        let screen = render_mode(&mut fx, FxBlend::Screen, true);
        let overlay = render_mode(&mut fx, FxBlend::Overlay, true);
        let soft_light = render_mode(&mut fx, FxBlend::SoftLight, true);

        // Outside the glow, all modes leave #FAF7F2 cream paper untouched.
        for out in [&normal, &multiply, &screen, &overlay, &soft_light] {
            let corner = px(out, w, 2, 2);
            assert!(
                corner[0].abs_diff(0xfa) <= 1 && corner[1].abs_diff(0xf7) <= 1 && corner[2].abs_diff(0xf2) <= 1,
                "srgb={srgb} untouched cream paper at (2,2): {corner:?}"
            );
        }

        // At the warm glow rim (32, 48): Normal washes out toward white on cream paper, whereas
        // Multiply and SoftLight deepen the blue/green channels to a warm amber tone.
        let rim_norm = px(&normal, w, 32, 48);
        let rim_mul = px(&multiply, w, 32, 48);
        let rim_scr = px(&screen, w, 32, 48);
        let rim_ovl = px(&overlay, w, 32, 48);
        let rim_soft = px(&soft_light, w, 32, 48);
        assert!(
            rim_mul[2] + 40 < rim_norm[2] && rim_mul[1] + 20 < rim_norm[1] && rim_mul[0] > rim_mul[1] && rim_mul[1] > rim_mul[2],
            "srgb={srgb} Multiply deepens cream paper into warm amber ({rim_mul:?}) vs Normal ({rim_norm:?})"
        );
        assert!(
            rim_scr[0] >= 0xfa && rim_scr[1] >= rim_mul[1] && rim_scr[2] >= rim_mul[2],
            "srgb={srgb} Screen lifts above Multiply: screen={rim_scr:?}, mul={rim_mul:?}"
        );
        assert_ne!(rim_ovl, rim_norm, "srgb={srgb} Overlay differs from Normal on cream paper");
        assert_ne!(rim_soft, rim_norm, "srgb={srgb} SoftLight differs from Normal on cream paper");
        assert_ne!(rim_ovl, rim_soft, "srgb={srgb} Overlay and SoftLight are distinct");

        // Without a bound backdrop (e.g. a target lacking COPY_SRC), sampled modes
        // degrade cleanly to Normal.
        let overlay_no_bd = render_mode(&mut fx, FxBlend::Overlay, false);
        let soft_no_bd = render_mode(&mut fx, FxBlend::SoftLight, false);
        let multiply_no_bd = render_mode(&mut fx, FxBlend::Multiply, false);
        assert_eq!(multiply_no_bd, normal, "srgb={srgb} Multiply without backdrop falls back to Normal");
        assert_eq!(overlay_no_bd, normal, "srgb={srgb} Overlay without backdrop falls back to Normal");
        assert_eq!(soft_no_bd, normal, "srgb={srgb} SoftLight without backdrop falls back to Normal");
    }
}

fn lens_veil_scene(_: &(), _: &mut Cx<()>) -> El {
    el().size(96.0, 96.0)
        .fill(hex("#e8f4ff").unwrap())
        .child(effect(1).effect_backdrop(true).absolute(16.0, 16.0).size(64.0, 64.0).radius(16.0))
}

fn veil_lens(veil: f32, presence: f32) -> Fx {
    Fx::lens(LensParams {
        depth: 0.0,
        magnification: 1.0,
        shadow: 0.0,
        rim: 1.6,
        tint: rgb(0x18181b),
        veil,
        presence,
        ..Default::default()
    })
}

#[test]
fn lens_veil_mixes_tint_under_rim_light_and_scales_with_presence() {
    if !Gpu::test_adapter_available() { return; }
    for srgb in [false, true] {
        let (w, base) = snap_with("veil-0", lens_veil_scene, srgb, Arc::default(), 1, || veil_lens(0.0, 1.0));
        let (_, mid) = snap_with("veil-60", lens_veil_scene, srgb, Arc::default(), 1, || veil_lens(0.6, 1.0));
        let (_, full) = snap_with("veil-100", lens_veil_scene, srgb, Arc::default(), 1, || veil_lens(1.0, 1.0));
        let (_, absent) = snap_with("veil-p0", lens_veil_scene, srgb, Arc::default(), 1, || veil_lens(0.6, 0.0));

        // Default veil == 0.0 matches explicit default lens bit-identically.
        let (_, default_lens) = snap_with("veil-def", lens_veil_scene, srgb, Arc::default(), 1, || {
            Fx::lens(LensParams { depth: 0.0, magnification: 1.0, shadow: 0.0, rim: 1.6, tint: rgb(0x18181b), ..Default::default() })
        });
        assert_eq!(base, default_lens, "srgb={srgb}: default veil=0 must draw bit-identically");

        // Interior darkens monotonically toward #18181b (24, 24, 27) as veil increases.
        let p0 = px(&base, w, 48, 48);
        let p60 = px(&mid, w, 48, 48);
        let p100 = px(&full, w, 48, 48);
        assert!(
            p0[0] > p60[0] + 40 && p60[0] > p100[0] + 40,
            "srgb={srgb}: interior darkens with veil: 0.0={p0:?}, 0.6={p60:?}, 1.0={p100:?}"
        );
        assert!(
            p100[0] <= 40 && p100[1] <= 40 && p100[2] <= 45,
            "srgb={srgb}: veil=1.0 reaches dark tint #18181b: {p100:?}"
        );

        // Rim light sits above the veil: the lit top rim at (48, 17) stays distinctly brighter than the dark body.
        let rim_px = px(&full, w, 48, 17);
        assert!(
            rim_px[0] > p100[0] + 45 && rim_px[1] > p100[1] + 45 && rim_px[2] > p100[2] + 45,
            "srgb={srgb}: specular rim stays visible over veil=1.0: rim={rim_px:?} vs body={p100:?}"
        );

        // At presence = 0, veil does not paint over the backdrop (#e8f4ff = 232, 244, 255).
        let p_absent = px(&absent, w, 48, 48);
        assert!(
            p_absent[0].abs_diff(0xe8) <= 3 && p_absent[1].abs_diff(0xf4) <= 3 && p_absent[2].abs_diff(0xff) <= 3,
            "srgb={srgb}: presence=0 suppresses veil: {p_absent:?}"
        );
    }
}

fn wide_step_lens_scene(_: &(), _: &mut Cx<()>) -> El {
    el().size(96.0, 96.0)
        .fill(hex("#202020").unwrap())
        .child(el().absolute(0.0, 0.0).size(48.0, 96.0).fill(hex("#00e5ff").unwrap()))
        .child(effect(1).effect_backdrop(true).absolute(8.0, 8.0).size(80.0, 80.0))
}

fn sigma_lens(frost_sigma: f32) -> Fx {
    Fx::lens(LensParams {
        frost: 1.0,
        frost_sigma,
        depth: 0.0,
        magnification: 1.0,
        shadow: 0.0,
        rim: 0.0,
        ..Default::default()
    })
}

#[test]
fn lens_frost_sigma_widens_blur_monotonically_above_18_pt() {
    if !Gpu::test_adapter_available() { return; }
    // Render at 2x scale (192x192 device px) so 32 pt = 64 device px reaches the blur pyramid's top mip.
    let (w, s0) = snap_with("sigma-0", wide_step_lens_scene, false, Arc::default(), 2, || sigma_lens(0.0));
    let (_, s6) = snap_with("sigma-6", wide_step_lens_scene, false, Arc::default(), 2, || sigma_lens(6.0));
    let (_, s18) = snap_with("sigma-18", wide_step_lens_scene, false, Arc::default(), 2, || sigma_lens(18.0));
    let (_, s18_def) = snap_with("sigma-def", wide_step_lens_scene, false, Arc::default(), 2, || {
        Fx::lens(LensParams { frost: 1.0, depth: 0.0, magnification: 1.0, shadow: 0.0, rim: 0.0, ..Default::default() })
    });
    let (_, s32) = snap_with("sigma-32", wide_step_lens_scene, false, Arc::default(), 2, || sigma_lens(32.0));

    assert_eq!(s18, s18_def, "default frost_sigma must match explicit 18.0 pt bit-identically");

    // Zero sigma keeps the x=48 pt (px=96) step sharp (no fallback spiral blur across x=52 pt / px=104).
    let sharp = px(&s0, w, 104, 96);
    assert!(sharp[0].abs_diff(32) <= 4 && sharp[2].abs_diff(32) <= 4, "frost_sigma=0 stays sharp: {sharp:?}");

    // At x = 68 pt (px = 136, 20 pt = 40 device px past the cyan step), cyan bleeds further as sigma grows:
    // 6 pt < 18 pt < 32 pt.
    let p6 = px(&s6, w, 136, 96);
    let p18 = px(&s18, w, 136, 96);
    let p32 = px(&s32, w, 136, 96);
    assert!(
        p6[2] + 8 < p18[2] && p18[2] + 8 < p32[2],
        "cyan spread at 20 pt past step grows monotonically with frost_sigma: 6pt={p6:?}, 18pt={p18:?}, 32pt={p32:?}"
    );
}

fn self_fading_glass_scene(_: &(), _: &mut Cx<()>) -> El {
    background()
        .child(el().absolute(0.0, 0.0).size(48.0, 96.0).fill(hex("#00e5ff").unwrap()))
        .child(
            el().absolute(16.0, 16.0).size(64.0, 64.0).opacity(0.5)
                .effect(1).effect_backdrop(true).effect_applies_opacity(true)
                .child(el().absolute(48.0, 48.0).size(10.0, 10.0).fill(hex("#ffffff").unwrap())),
        )
}

fn ancestor_fading_glass_scene(_: &(), _: &mut Cx<()>) -> El {
    background()
        .child(el().absolute(0.0, 0.0).size(48.0, 96.0).fill(hex("#00e5ff").unwrap()))
        .child(
            el().absolute(16.0, 16.0).size(64.0, 64.0).opacity(0.5)
                .child(effect(1).effect_backdrop(true).effect_applies_opacity(true).absolute(0.0, 0.0).size(64.0, 64.0)),
        )
}

fn ancestor_with_content_and_self_fading_glass_scene(_: &(), _: &mut Cx<()>) -> El {
    background().child(
        el().absolute(16.0, 16.0).size(64.0, 64.0).opacity(0.5)
            .child(el().absolute(0.0, 0.0).size(32.0, 64.0).fill(hex("#00e5ff").unwrap()))
            .child(effect(1).effect_backdrop(true).effect_applies_opacity(true).absolute(0.0, 0.0).size(64.0, 64.0).opacity(0.5)),
    )
}

/// A frosted glass lens with `effect_applies_opacity(true)` sees and blurs the real window
/// backdrop while fading on its own (zero `Rgba16Float` layer), while a fading ancestor still
/// forms a Backdrop Root whose layer scopes its glass children (matching `El::backdrop_blur` / #1800).
#[test]
fn self_fading_frosted_glass_samples_real_backdrop_while_fading_ancestor_stays_backdrop_root() {
    if !Gpu::test_adapter_available() { return; }
    let self_formats = Arc::default();
    let (w, self_faded) = snap_by_mark("self-fade-glass", self_fading_glass_scene, false, Arc::clone(&self_formats), frosted_glass_fx);
    assert!(
        self_formats.lock().unwrap().iter().all(|(_, in_layer)| !in_layer),
        "self-fading glass lens must draw in the frame pass, not an isolated layer: {:?}",
        self_formats.lock().unwrap()
    );
    // At (54, 48), 6 px right of the x=48 cyan seam, the frosted glass blurs real cyan into the dark half.
    let blurred = px(&self_faded, w, 54, 48);
    assert!(blurred[1] > 42 && blurred[2] > 48, "self-fading glass blurs the real cyan backdrop: {blurred:?}");

    // Fading ancestor with empty layer: acts as Backdrop Root, so the outer cyan does not bleed to (54, 48).
    let anc_formats = Arc::default();
    let (_, anc_faded) = snap_by_mark("anc-fade-glass", ancestor_fading_glass_scene, false, Arc::clone(&anc_formats), frosted_glass_fx);
    assert!(
        anc_formats.lock().unwrap().contains(&(rune_gpu::TextureFormat::Rgba8UnormSrgb, true)),
        "fading ancestor must keep an isolated Backdrop Root layer: {:?}",
        anc_formats.lock().unwrap()
    );
    let isolated = px(&anc_faded, w, 54, 48);
    assert!(isolated[1] <= 38 && isolated[2] <= 38, "fading ancestor stays a Backdrop Root (no outer cyan bleed): {isolated:?}");

    // Self-fading glass child inside a fading ancestor that drew a cyan stripe: pierces only its
    // own fade, so it blurs the ancestor's stripe into (52, 48) instead of seeing an empty inner layer.
    let (_, nested) = snap_by_mark("anc-content-self-fade-glass", ancestor_with_content_and_self_fading_glass_scene, false, Arc::default(), frosted_glass_fx);
    let nested_px = px(&nested, w, 52, 48);
    assert!(nested_px[1] > 38 && nested_px[2] > 42, "self-fading glass child blurs its fading ancestor's own stripe: {nested_px:?}");
}

fn half_transparent_lens_scene(_: &(), _: &mut Cx<()>) -> El {
    // Three 32px vertical bands under the lens [16..80, 16..80]:
    //   x in [0..32):  opaque backdrop (alpha = 1.0)
    //   x in [32..64): partial-alpha backdrop (alpha = 0.5)
    //   x in [64..96): transparent hole (alpha = 0.0)
    let semi = hex("#204060").unwrap().alpha(0.5);
    el().size(96.0, 96.0)
        .child(el().absolute(0.0, 0.0).size(32.0, 96.0).fill(hex("#204060").unwrap()))
        .child(el().absolute(32.0, 0.0).size(32.0, 96.0).fill(semi))
        .child(effect(1).effect_backdrop(true).absolute(16.0, 16.0).size(64.0, 64.0))
}

fn snap_transparent_lens(name: &'static str, srgb: bool, preserve_backdrop_alpha: bool, veil: f32) -> (u32, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("rune-fx-layer-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("snap.png");
    thread_local! { static CFG: std::cell::Cell<(bool, f32)> = const { std::cell::Cell::new((false, 0.0)) }; }
    CFG.set((preserve_backdrop_alpha, veil));
    App::new(AppSpec::new(name, (96.0, 96.0), || (), half_transparent_lens_scene))
        .transparent(true)
        .compositor(Dusk {
            fx: None,
            formats: Arc::default(),
            effect: |_| {
                let (preserve, v) = CFG.get();
                Fx::lens(LensParams {
                    frost: 1.0,
                    veil: v,
                    tint: rgb(0xffffff),
                    depth: 0.0,
                    magnification: 1.0,
                    shadow: 0.0,
                    rim: 0.0,
                    preserve_backdrop_alpha: preserve,
                    ..Default::default()
                })
            },
        })
        .srgb_blend(srgb)
        .args(["--snap".to_string(), path.to_str().unwrap().to_string(), "--scale".to_string(), "1".to_string()])
        .try_run()
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let decoded = rune_codecs::png::decode_rgba8(&bytes, rune_codecs::DecodeLimits::default()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    (decoded.info.width, decoded.pixels)
}

#[test]
fn lens_preserve_backdrop_alpha_keeps_veil_alpha_in_both_blend_modes() {
    if !Gpu::test_adapter_available() { return; }
    let alpha_at = |rgba: &[u8], w: u32, x: u32, y: u32| rgba[((y * w + x) * 4 + 3) as usize];
    for srgb in [false, true] {
        let tag = if srgb { "srgb" } else { "lin" };
        let (w, opaque) = snap_transparent_lens(if srgb { "lens-off-srgb" } else { "lens-off-lin" }, srgb, false, 0.4);
        let (_, kept_v40) = snap_transparent_lens(if srgb { "lens-on-40-srgb" } else { "lens-on-40-lin" }, srgb, true, 0.4);
        let (_, kept_v00) = snap_transparent_lens(if srgb { "lens-on-00-srgb" } else { "lens-on-00-lin" }, srgb, true, 0.0);
        let (_, kept_v25) = snap_transparent_lens(if srgb { "lens-on-25-srgb" } else { "lens-on-25-lin" }, srgb, true, 0.25);

        // Over transparent hole (x = 72, y = 48): default forces alpha 255; preserve_backdrop_alpha
        // preserves veil alpha (0.0 -> 0, 0.4 -> ~102) even with frost: 1.0 running blur_backdrop.
        assert_eq!(alpha_at(&opaque, w, 72, 48), 255, "{tag}: default lens outputs opaque alpha");
        assert!(alpha_at(&kept_v00, w, 72, 48) <= 2, "{tag}: veil=0 over hole stays alpha 0");
        let a_trans = alpha_at(&kept_v40, w, 72, 48);
        assert!((94..=110).contains(&a_trans), "{tag}: veil=0.4 over hole -> ~102, got {a_trans}");

        // Over partial-alpha band (x = 48, y = 48, backdrop.a = 0.5): NO double compositing!
        // veil=0.0 -> ~128 (0.5, not 0.75/191); veil=0.25 -> ~159 (0.25 + 0.5 * 0.75 = 0.625).
        let a_semi_0 = alpha_at(&kept_v00, w, 48, 48);
        assert!((122..=134).contains(&a_semi_0), "{tag}: veil=0 over a=0.5 must stay ~128, got {a_semi_0}");
        let a_semi_25 = alpha_at(&kept_v25, w, 48, 48);
        assert!((153..=165).contains(&a_semi_25), "{tag}: veil=0.25 over a=0.5 must be ~159, got {a_semi_25}");

        // Over opaque band (x = 24, y = 48, backdrop.a = 1.0): full lens stays opaque 255.
        assert_eq!(alpha_at(&kept_v00, w, 24, 48), 255, "{tag}: opaque backdrop stays alpha 255");
        assert_eq!(alpha_at(&kept_v40, w, 24, 48), 255, "{tag}: opaque backdrop stays alpha 255");
    }
}

/// Writes `demo/fx/in-layer.png`: a fill in a faded, rounded, clipped card, linear blend on the
/// left and gamma blend on the right. `cargo test -p rune-fx --test integration in_layer:: -- --ignored`.
#[test]
#[ignore]
fn write_demo_still() {
    let (w, linear) = snap_at("demo-lin", faded_rounded, false, Arc::default(), 3);
    let (_, gamma) = snap_at("demo-gam", faded_rounded, true, Arc::default(), 3);
    let h = linear.len() as u32 / 4 / w;
    let mut out = Vec::with_capacity(linear.len() * 2);
    for y in 0..h as usize {
        let row = y * w as usize * 4..(y + 1) * w as usize * 4;
        out.extend_from_slice(&linear[row.clone()]);
        out.extend_from_slice(&gamma[row]);
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo/fx/in-layer.png");
    let encoded = rune_codecs::png::encode_rgba8(w * 2, h, &out).unwrap();
    std::fs::write(path, encoded).unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn set_layer_backdrop_preserves_source_texture_view() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let view = |label| {
        gpu.device
            .create_texture(&rune_gpu::TextureDescriptor {
                label: Some(label),
                size: rune_gpu::Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: fmt,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default())
    };
    let (bd, src_a, src_b) = (view("fx-bd"), view("fx-src-a"), view("fx-src-b"));
    let img = |slot: Option<u32>| {
        let shape = Shape::rounded(0.0, 0.0, 16.0, 16.0, 0.0);
        let layer = Fx::fill(DitherParams { input: FillInput::Image, ..DitherParams::bayer() }).on(shape);
        match slot {
            Some(s) => layer.source(s, shape.rect),
            None => layer,
        }
    };
    let slot = FxSlot::default().blend(FxBlend::Multiply).backdrop_srgb(false);
    let mut fx = FxRenderer::new(&gpu.device, fmt, FxOptions::default());
    let l0 = [img(Some(0))];
    fx.prepare_with_slots(&gpu.device, &gpu.queue, &FxFrame { viewport: [16, 16], scale: 1.0, layers: &l0, backdrop: Some(&bd), sources: &[&src_a] }, &[slot]);
    let bg_a = fx.layer_bind_group(0).expect("prepared with frame backdrop").clone();
    let layers = [img(Some(0)), img(Some(1)), img(None)];
    fx.prepare_with_slots(&gpu.device, &gpu.queue, &FxFrame { viewport: [16, 16], scale: 1.0, layers: &layers, backdrop: None, sources: &[&src_a, &src_b] }, &[slot, slot, slot]);
    for i in 0..layers.len() {
        fx.set_layer_backdrop(&gpu.device, &bd, i);
    }
    assert_eq!(fx.layer_bind_group(0), Some(&bg_a), "set_layer_backdrop must keep src_a");
    assert_ne!(fx.layer_bind_group(1), Some(&bg_a), "distinct source must not collapse onto src_a");
    assert_ne!(fx.layer_bind_group(0), fx.layer_bind_group(2), "source must not revert to dummy");
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}
