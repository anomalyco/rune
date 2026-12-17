use super::*;
use crate::params::invert;

/// What a WGSL struct should lay out as in Rust: its name, size, and each field's name and offset.
type StructLayout<'a> = (&'a str, usize, &'a [(&'a str, usize)]);

#[test]
fn sparkle_cap_and_tables_reach_64_without_regrowing() {
    let p = SparkleParams { count: 100, burst: Some(0.0), life: 10.0, ..Default::default() };
    let layer = Fx::sparkles(p).on(card()).at(1.0);
    let (_, packed, _) = layer.pack().unwrap();
    assert_eq!(packed.p0[0], 64.0);
    assert_eq!(layer.fx.cost().samples, 128);
    let mut table = Vec::with_capacity(128);
    let capacity = table.capacity();
    let (_, count) = cpu::sparkles(&p, card().rect, 1.0, 1, false, &mut table);
    assert!(count > 32.0 && count <= 64.0);
    assert_eq!(table.len(), count as usize * 2);
    assert_eq!(table.capacity(), capacity);
}

fn card() -> Shape {
    Shape::rounded(100.0, 100.0, 200.0, 120.0, 16.0)
}

#[test]
fn idle_layers_cost_nothing() {
    let l = Fx::glow(GlowParams { intensity: 0.0, ..Default::default() }).on(card());
    assert!(l.pack().is_none());
    let l = Fx::glow(GlowParams { heat: 0.0, ..Default::default() }).on(card());
    assert!(l.pack().is_none(), "a fully cooled light is culled");
    let ripple = PulseParams { style: PulseStyle::Ripple { at: [150.0, 150.0] }, t0: 1.0, duration: 0.5, ..Default::default() };
    assert!(Fx::pulse(ripple).on(card()).at(0.5).pack().is_none(), "before the tap");
    assert!(Fx::pulse(ripple).on(card()).at(1.2).pack().is_some());
    assert!(Fx::pulse(ripple).on(card()).at(1.6).pack().is_none(), "after the ripple");
    assert!(!Fx::pulse(ripple).on(card()).at(1.6).is_animating());
    let shock = DistortParams::shockwave([0.0, 0.0], 0.0);
    assert!(Fx::distort(shock).on(card()).at(2.0).pack().is_none());
}

#[test]
fn layers_that_draw_nothing_never_keep_the_loop_awake() {
    let glow = GlowParams { breathe: 0.3, ..Default::default() };
    let pulse = PulseParams::default();
    let electric = ElectricParams::default();
    let fire = FireParams::default();
    let haze = |amount| DistortParams::HeatHaze { height: 40.0, scale: 14.0, speed: 2.2, amount, whole_shape: false };
    let chroma = |glitch| DistortParams::ChromaSplit { offset: [0.0, 0.0], glitch, feather: 0.0 };
    let shimmer = ShimmerParams::default();
    let sparkles = SparkleParams::default();
    let aurora = AuroraParams::default();
    let grain = GrainParams { fps: 24.0, ..Default::default() };
    let pairs = [
        (Fx::glow(glow), Fx::glow(GlowParams { intensity: 0.0, ..glow })),
        (Fx::glow(glow), Fx::glow(GlowParams { heat: 0.0, ..glow })),
        (Fx::pulse(pulse), Fx::pulse(PulseParams { intensity: 0.0, ..pulse })),
        (Fx::electric(electric), Fx::electric(ElectricParams { intensity: 0.0, ..electric })),
        (Fx::fire(fire), Fx::fire(FireParams { intensity: 0.0, ..fire })),
        (Fx::distort(haze(1.6)), Fx::distort(haze(0.0))),
        (Fx::distort(chroma(0.5)), Fx::distort(chroma(0.0))),
        (Fx::shimmer(shimmer), Fx::shimmer(ShimmerParams { intensity: 0.0, base_alpha: 0.0, ..shimmer })),
        (Fx::sparkles(sparkles), Fx::sparkles(SparkleParams { intensity: 0.0, ..sparkles })),
        (Fx::sparkles(sparkles), Fx::sparkles(SparkleParams { count: 0, ..sparkles })),
        (Fx::aurora(aurora), Fx::aurora(AuroraParams { intensity: 0.0, ..aurora })),
        (Fx::grain(grain), Fx::grain(GrainParams { amount: 0.0, ..grain })),
    ];
    for (live, silent) in pairs {
        let live = live.on(card()).at(1.0);
        assert!(live.is_animating() && live.pack().is_some(), "{live:?}");
        assert!(!live.clone().opacity(0.0).is_animating(), "zero opacity: {live:?}");
        let silent = silent.on(card()).at(1.0);
        assert!(!silent.is_animating() && silent.pack().is_none(), "{silent:?}");
    }
}

#[test]
fn a_ping_ticks_until_its_shot_has_cooled() {
    let ping = PulseParams { style: PulseStyle::Ping { from: [0.0, 0.0], dir: [1.0, 0.0], travel: 200.0 }, t0: 1.0, duration: 0.5, ..Default::default() };
    let at = |t: f32| Fx::pulse(ping).on(card()).at(t);
    let cooling = 1.0 + 0.5 * 2.1;
    assert!(at(cooling).pack().is_some(), "still drawn while it cools");
    assert!(at(cooling).is_animating(), "so the loop keeps ticking");
    let done = 1.0 + 0.5 * 2.3;
    assert!(at(done).pack().is_none() && !at(done).is_animating());
}

#[test]
fn one_shots_overlap_and_retire_by_fading() {
    let mut p = OneShots::new(3);
    for k in 0..3 {
        p.trigger(k as f32 * 0.1, k);
    }
    let live: Vec<_> = p.live(0.25, 1.0).map(|(s, o)| (s.data, o)).collect();
    assert_eq!(live, vec![(0, 1.0), (1, 1.0), (2, 1.0)], "a retrigger never restarts or cuts the running ones");
    // Full: the oldest fades out over FADE instead of vanishing.
    p.trigger(0.3, 3);
    let o0 = |t: f32| p.live(t, 1.0).find(|(s, _)| s.data == 0).map_or(0.0, |(_, o)| o);
    assert_eq!(o0(0.3), 1.0);
    let mut prev = 1.0;
    for i in 1..=20 {
        let v = o0(0.3 + i as f32 * OneShots::<i32>::FADE / 20.0);
        assert!(v <= prev && prev - v < 0.2, "fades smoothly: {prev} -> {v}");
        prev = v;
    }
    assert_eq!(prev, 0.0);
    assert_eq!(p.live(0.31, 1.0).filter(|(_, o)| *o == 1.0).count(), 3);
    // A storm of triggers stays bounded.
    for k in 0..100 {
        p.trigger(0.4 + k as f32 * 0.001, k);
    }
    assert!(p.live(0.5, 1.0).count() <= 6);
    let seeds: std::collections::HashSet<u32> = p.live(0.5, 1.0).map(|(s, _)| s.seed).collect();
    assert!(seeds.len() > 1, "instances get distinct seeds");
}

#[test]
fn opacity_zero_is_culled() {
    assert!(Fx::glow(GlowParams::default()).on(card()).opacity(0.0).pack().is_none());
    let (_, i, _) = Fx::glow(GlowParams::default()).on(card()).opacity(0.4).pack().unwrap();
    assert_eq!(i.shape[2], 0.4);
}

#[test]
fn zaps_and_bursts_live_out_their_window_then_cull() {
    let zap = Fx::electric(ElectricParams { style: ElectricStyle::Arc { a: [0.0, 0.0], b: [200.0, 40.0] }, zap: Some(1.0), ..Default::default() }).on(card());
    assert!(zap.clone().at(0.9).pack().is_none());
    assert!(zap.clone().at(1.2).pack().is_some() && zap.clone().at(1.2).is_animating());
    assert!(zap.clone().at(1.0 + ElectricParams::ZAP_LIFE + 0.01).pack().is_none());
    let p = SparkleParams { burst: Some(2.0), ..Default::default() };
    let burst = Fx::sparkles(p).on(card());
    assert!(burst.clone().at(2.3).pack().is_some());
    assert!(!burst.clone().at(2.0 + p.burst_life() + 0.01).is_animating());
    let mut data = Vec::new();
    let (_, n) = cpu::sparkles(&p, card().rect, 2.0 + p.burst_life() + 0.01, 1, false, &mut data);
    assert_eq!(n, 0.0, "every burst star is gone by burst_life()");

    let dense = SparkleParams { count: 64, burst: Some(0.0), life: 2.0, ..Default::default() };
    let (_, inst, _) = Fx::sparkles(dense).on(card()).at(0.3).pack().unwrap();
    assert_eq!(inst.p0[0], 64.0);
    assert_eq!(Fx::sparkles(SparkleParams { count: 100, ..dense }).cost().samples, 128);
    data.clear();
    let (_, n64) = cpu::sparkles(&dense, card().rect, 0.3, 1, false, &mut data);
    assert_eq!(n64, 64.0, "all 64 burst stars are emitted within the cap");
    assert_eq!(data.len(), 128, "two vec4f entries per star");
}

#[test]
fn motion_blur_is_one_sample_at_rest_and_scales_with_speed() {
    let rest = Rect::new(0.0, 0.0, 100.0, 60.0);
    let p = MotionBlurParams::default();
    let still = MotionSamples::from_track(&p, rest, 1.0, 2.0, |_| Pose::default());
    assert_eq!(still.count, 1);
    assert!(!still.is_moving());
    let slow = MotionSamples::from_track(&p, rest, 1.0, 2.0, |t| Pose { x: t * 300.0, ..Default::default() });
    let fast = MotionSamples::from_track(&p, rest, 1.0, 2.0, |t| Pose { x: t * 1500.0, ..Default::default() });
    assert!(slow.count > 1 && fast.count > slow.count, "{} {}", slow.count, fast.count);
    let w: f32 = fast.xforms[..fast.count as usize].iter().map(|x| x[6]).sum();
    assert!((w - 1.0).abs() < 1e-4, "shutter weights sum to opacity: {w}");
    // Bounds cover the swept rect.
    assert!(fast.bounds.w > rest.w + 10.0);
}

#[test]
fn pose_inverse_round_trips() {
    let rest = Rect::new(10.0, 20.0, 100.0, 60.0);
    let pose = Pose { x: 33.0, y: -7.0, rotation: 0.4, scale: 1.3, opacity: 1.0 };
    let inv = invert(pose.affine(rest));
    let p = pose.apply(rest, [25.0, 40.0]);
    let back = [inv[0] * p[0] + inv[2] * p[1] + inv[4], inv[1] * p[0] + inv[3] * p[1] + inv[5]];
    assert!((back[0] - 25.0).abs() < 1e-3 && (back[1] - 40.0).abs() < 1e-3, "{back:?}");
}

#[test]
fn phase_never_jumps_when_speed_changes() {
    let mut ph = Phase::new(1.0);
    let before = ph.at(2.0);
    ph.set_speed(2.0, 3.0);
    assert!((ph.at(2.0) - before).abs() < 1e-6);
    assert!((ph.at(2.1) - before - 0.3).abs() < 1e-5);
}

#[test]
fn heat_cools_continuously() {
    let mut h = Heat::new(0.1, 0.3);
    h.set(0.0, true);
    let lit = h.at(0.5);
    assert!((lit - 1.0).abs() < 1e-6);
    h.set(0.5, false);
    assert!((h.at(0.5) - lit).abs() < 1e-6, "no cut at switch-off");
    let mut prev = h.at(0.5);
    for i in 1..100 {
        let v = h.at(0.5 + i as f32 * 0.01);
        assert!(v < prev && prev - v < 0.05, "monotonic, no step");
        prev = v;
    }
    // Switching back on mid-cool resumes from the current heat.
    let mid = h.at(0.7);
    h.set(0.7, true);
    assert!((h.at(0.7) - mid).abs() < 1e-6);
}

#[test]
fn a_lit_heat_stops_asking_for_frames_once_warm() {
    let mut h = Heat::new(0.1, 0.3);
    assert!(!h.is_active(0.0), "cold and off");
    h.set(1.0, true);
    assert!(h.is_active(1.05), "warming");
    assert_eq!(h.at(1.2), 1.0);
    assert!(!h.is_active(1.2), "fully lit holds still");
    h.set(1.2, true);
    assert!(!h.is_active(1.3), "switching on again while on changes nothing");
    h.set(2.0, false);
    assert!(h.is_active(2.5), "cooling");
    assert!(!h.is_active(10.0), "cooled");
}

#[test]
fn cpu_noise_is_bounded_periodic_and_deterministic() {
    for i in 0..2000 {
        let x = i as f32 * 0.173;
        let v = cpu::gnoise(x, x * 0.37, 0, 9);
        assert!(v.abs() <= 1.01, "{v}");
        assert_eq!(v, cpu::gnoise(x, x * 0.37, 0, 9));
        let a = cpu::gnoise(x, 0.4, 7, 3);
        let b = cpu::gnoise(x + 7.0, 0.4, 7, 3);
        assert!((a - b).abs() < 1e-4, "periodic in x");
    }
}

#[test]
fn electric_tables_have_the_declared_layout() {
    let mut data = Vec::new();
    let p = ElectricParams { style: ElectricStyle::Arc { a: [0.0, 0.0], b: [300.0, 0.0] }, strands: 2, forks: 1.0, ..Default::default() };
    let xf = cpu::electric(&p, card(), 1.7, 3, false, &mut data);
    let (n, forks, strands) = (xf[1] as usize, xf[2] as usize, xf[3] as usize);
    assert_eq!(data.len(), 2 + 2 * strands * n / 4 + forks * 6);
    // Endpoints are pinned.
    assert!(data[2][0].abs() < 1e-3);
    let reduced = cpu::electric(&p, card(), 1.7, 3, true, &mut Vec::new());
    assert_eq!(reduced[2], 0.0, "reduced motion: no forks");
}

#[test]
fn zero_amplitude_electricity_is_a_straight_finite_line() {
    for style in [ElectricStyle::Arc { a: [0.0, 0.0], b: [300.0, 0.0] }, ElectricStyle::Border] {
        let p = ElectricParams { style, amplitude: 0.0, forks: 1.0, ..Default::default() };
        for t in [0.0, 0.4, 1.7] {
            let mut data = Vec::new();
            cpu::electric(&p, card(), t, 3, false, &mut data);
            assert!(data.iter().flatten().all(|v| v.is_finite()), "{style:?} at {t}");
        }
    }
}

#[test]
fn lens_veil_packs_in_c0_alpha_and_clamps_edges() {
    let def = LensParams::default();
    assert_eq!(def.veil, 0.0);
    assert_eq!(def.frost_sigma, LensParams::DEFAULT_FROST_SIGMA);
    assert_eq!(LensParams::DEFAULT_FROST_SIGMA, 18.0);

    let layer = Fx::lens(def).on(card());
    assert!(!layer.is_animating());
    let (_, inst, _) = layer.pack().unwrap();
    assert_eq!(inst.c0, [1.0, 1.0, 1.0, 0.0]);

    let dark = rgb(0x18181b);
    let veiled = Fx::lens(LensParams { tint: dark, veil: 0.6, ..Default::default() }).on(card());
    assert!(!veiled.is_animating());
    let (_, inst, _) = veiled.pack().unwrap();
    assert_eq!(inst.c0, [dark.0[0], dark.0[1], dark.0[2], 0.6]);

    for (raw, want) in [
        (-0.5, 0.0),
        (0.0, 0.0),
        (0.35, 0.35),
        (1.0, 1.0),
        (2.5, 1.0),
        (f32::NAN, 0.0),
        (f32::INFINITY, 0.0),
        (f32::NEG_INFINITY, 0.0),
    ] {
        let (_, inst, _) = Fx::lens(LensParams { tint: dark, veil: raw, ..Default::default() }).on(card()).pack().unwrap();
        assert_eq!(inst.c0[3], want, "veil={raw:?}");
    }
}

#[test]
fn lens_frost_blur_pt_scales_with_frost_sigma_and_clamps_edges() {
    assert_eq!(crate::pack::LENS_FROST_SIGMA, LensParams::DEFAULT_FROST_SIGMA);
    assert_eq!(LensParams::default().frost_blur_pt(), 0.0);
    assert_eq!(LensParams { frost: 1.0, ..Default::default() }.frost_blur_pt(), 18.0);
    assert_eq!(LensParams { frost: 0.5, ..Default::default() }.frost_blur_pt(), 9.0);
    assert_eq!(LensParams { frost: 1.0, frost_sigma: 6.0, ..Default::default() }.frost_blur_pt(), 6.0);
    assert_eq!(LensParams { frost: 1.0, frost_sigma: 32.0, ..Default::default() }.frost_blur_pt(), 32.0);
    assert_eq!(LensParams { frost: 1.0, frost_sigma: 1000.0, ..Default::default() }.frost_blur_pt(), 1000.0);
    assert_eq!(LensParams { frost: 2.0, frost_sigma: 28.0, ..Default::default() }.frost_blur_pt(), 28.0);

    for (frost, sigma) in [
        (0.0, 28.0),
        (-0.5, 28.0),
        (1.0, 0.0),
        (1.0, -12.0),
        (f32::NAN, 18.0),
        (1.0, f32::NAN),
        (f32::INFINITY, 18.0),
        (1.0, f32::INFINITY),
        (1.0, f32::NEG_INFINITY),
    ] {
        let p = LensParams { frost, frost_sigma: sigma, ..Default::default() };
        assert_eq!(p.frost_blur_pt(), 0.0, "frost={frost:?}, frost_sigma={sigma:?}");
        let (_, inst, _) = Fx::lens(p).on(card()).pack().unwrap();
        assert_eq!(inst.p1[1], 0.0, "zero effective blur clears shader frost: frost={frost:?}, frost_sigma={sigma:?}");
    }

    // Fluted glass stays on the fixed 18 pt constant.
    assert_eq!(crate::pack::LENS_FROST_SIGMA, 18.0);
}

#[test]
fn a_frosted_lens_costs_more_samples_than_a_clear_one() {
    let clear = Fx::lens(LensParams::default());
    let frosted = Fx::lens(LensParams { frost: 1.0, ..Default::default() });
    assert_eq!(clear.cost().samples, 4, "a clear lens reads only its refracted taps");
    assert_eq!(frosted.cost().samples, 12, "frost adds a pyramid read per refracted channel");
    assert!(frosted.cost().samples > clear.cost().samples, "frost costs more than the clear lens it blurs");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wgsl_uniform_and_storage_layouts_match_rust() {
    use crate::pack::InstRaw;
    use crate::renderer::Globals;
    use crate::sim::SimUniform;
    use rune_wgsl::{parse_and_validate, struct_layout};

    let check = |label: &str, source: &str, structs: &[StructLayout<'_>]| {
        let module = parse_and_validate(source).unwrap_or_else(|e| panic!("{label}: {e}"));
        for &(name, size, expected) in structs {
            let layout = struct_layout(&module, name)
                .unwrap_or_else(|| panic!("{label}: WGSL struct {name} not found"));
            assert_eq!(layout.size as usize, size, "{label} {name} size");
            assert_eq!(layout.fields.len(), expected.len(), "{label} {name} member count");
            for (member, &(field, offset)) in layout.fields.iter().zip(expected) {
                assert_eq!(member.name.as_str(), field, "{label} {name}.{field} name");
                assert_eq!(member.offset as usize, offset, "{label} {name}.{field} offset");
            }
        }
    };

    let inst_fields: &[(&str, usize)] = &[
        ("rect", std::mem::offset_of!(InstRaw, rect)),
        ("shape", std::mem::offset_of!(InstRaw, shape)),
        ("bounds", std::mem::offset_of!(InstRaw, bounds)),
        ("c0", std::mem::offset_of!(InstRaw, c0)),
        ("c1", std::mem::offset_of!(InstRaw, c1)),
        ("c2", std::mem::offset_of!(InstRaw, c2)),
        ("p0", std::mem::offset_of!(InstRaw, p0)),
        ("p1", std::mem::offset_of!(InstRaw, p1)),
        ("p2", std::mem::offset_of!(InstRaw, p2)),
        ("p3", std::mem::offset_of!(InstRaw, p3)),
        ("t", std::mem::offset_of!(InstRaw, t)),
        ("aux", std::mem::offset_of!(InstRaw, aux)),
        ("aux2", std::mem::offset_of!(InstRaw, aux2)),
        ("xf", std::mem::offset_of!(InstRaw, xf)),
        ("clip", std::mem::offset_of!(InstRaw, clip)),
        ("fade", std::mem::offset_of!(InstRaw, fade)),
    ];
    let globals_fields: &[(&str, usize)] = &[
        ("viewport", std::mem::offset_of!(Globals, viewport)),
        ("dither", std::mem::offset_of!(Globals, dither)),
        ("srgb", std::mem::offset_of!(Globals, srgb)),
    ];
    let fx_src = format!("{}\n{}\n{}", crate::pipes::CLIP, crate::pipes::COMMON, crate::pipes::SOURCES[0].1);
    check(
        "common+glow.wgsl",
        &fx_src,
        &[
            ("Globals", std::mem::size_of::<Globals>(), globals_fields),
            ("Inst", std::mem::size_of::<InstRaw>(), inst_fields),
        ],
    );
    let distort_src = format!("{}\n{}\n{}", crate::pipes::CLIP, crate::pipes::COMMON, crate::pipes::SOURCES[4].1);
    check(
        "common+distort.wgsl",
        &distort_src,
        &[
            ("Globals", std::mem::size_of::<Globals>(), globals_fields),
            ("Inst", std::mem::size_of::<InstRaw>(), inst_fields),
        ],
    );

    let sim_fields: &[(&str, usize)] = &[
        ("dims", std::mem::offset_of!(SimUniform, dims)),
        ("origin", std::mem::offset_of!(SimUniform, origin)),
        ("shape", std::mem::offset_of!(SimUniform, shape)),
        ("shape2", std::mem::offset_of!(SimUniform, shape2)),
        ("fire", std::mem::offset_of!(SimUniform, fire)),
        ("fire2", std::mem::offset_of!(SimUniform, fire2)),
    ];
    check(
        "firesim.wgsl",
        include_str!("shaders/firesim.wgsl"),
        &[("P", std::mem::size_of::<SimUniform>(), sim_fields)],
    );
}

#[test]
fn blur_weight_pool_shares_constant_and_repeated_weights_and_bounds_at_256() {
    use crate::renderer::{BLUR_SLOTS, alloc_blur_weight};

    let mut weights = Vec::new();
    // Exact 1.0 always maps to permanent slot 0 without uploading or consuming capacity.
    assert_eq!(alloc_blur_weight(&mut weights, 1.0), Some((0, false)));
    assert!(weights.is_empty());

    // Signed zero normalizes to positive zero and deduplicates.
    assert_eq!(alloc_blur_weight(&mut weights, 0.0), Some((1, true)));
    assert_eq!(alloc_blur_weight(&mut weights, -0.0), Some((1, false)));

    // Repeated fractional weights reuse their slot without re-uploading.
    assert_eq!(alloc_blur_weight(&mut weights, 0.5), Some((2, true)));
    assert_eq!(alloc_blur_weight(&mut weights, 0.5), Some((2, false)));

    // Fill the remaining slots up to BLUR_SLOTS - 1 = 255 distinct fractional weights.
    for i in 3..BLUR_SLOTS {
        let frac = i as f32 / (BLUR_SLOTS as f32 + 1.0);
        assert_eq!(alloc_blur_weight(&mut weights, frac), Some((i, true)));
    }
    assert_eq!(weights.len(), BLUR_SLOTS - 1);

    // Existing weights and 1.0 still succeed when full; a brand-new weight falls back cleanly.
    assert_eq!(alloc_blur_weight(&mut weights, 1.0), Some((0, false)));
    assert_eq!(alloc_blur_weight(&mut weights, 0.5), Some((2, false)));
    assert_eq!(alloc_blur_weight(&mut weights, 0.123456), None);
    assert_eq!(weights.len(), BLUR_SLOTS - 1);

    // Clearing for the next frame restores capacity.
    weights.clear();
    assert_eq!(alloc_blur_weight(&mut weights, 0.123456), Some((1, true)));
}

#[test]
fn blur_attachments_clear_at_their_first_pass_of_a_frame_and_load_after() {
    use crate::renderer::blur_load;
    let clear = rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT);
    let mut cleared = 0;
    // One layer's passes: down mips 0..=2, then up mips 1, 0.
    for a in [0, 1, 2, 17, 16] {
        assert_eq!(blur_load(&mut cleared, a), clear, "attachment {a} starts the frame cleared");
    }
    // A second layer blurred before the first is drawn keeps what the first wrote.
    for a in [0, 1, 2, 3, 18, 17, 16] {
        let want = if matches!(a, 3 | 18) { clear } else { rune_gpu::LoadOp::Load };
        assert_eq!(blur_load(&mut cleared, a), want, "attachment {a}");
    }
    // `prepare` resets the mask for the next frame.
    cleared = 0;
    assert_eq!(blur_load(&mut cleared, 0), clear);
}

#[test]
fn support_needs_two_storage_buffers() {
    assert_eq!(fx_support(&rune_gpu::Limits::default()), Ok(()));
    assert_eq!(fx_support(&rune_gpu::Limits::downlevel_defaults()), Ok(()));
    assert_eq!(
        fx_support(&rune_gpu::Limits::downlevel_webgl2_defaults()),
        Err(FxUnsupported::StorageBuffers { needed: 2, allowed: 0 })
    );
    let one = rune_gpu::Limits { max_storage_buffers_per_shader_stage: 1, ..rune_gpu::Limits::default() };
    assert_eq!(fx_support(&one), Err(FxUnsupported::StorageBuffers { needed: 2, allowed: 1 }));
}

#[test]
fn motion_samples_stay_out_of_every_layer() {
    // `MotionSamples` is about 2 KiB; inline, it would make every `Fx` and `FxLayer` that big.
    assert!(std::mem::size_of::<MotionSamples>() > 2048);
    assert!(std::mem::size_of::<Fx>() <= 168, "Fx is {} bytes", std::mem::size_of::<Fx>());
    assert!(std::mem::size_of::<FxLayer>() <= 256, "FxLayer is {} bytes", std::mem::size_of::<FxLayer>());
    assert!(
        2_400 * std::mem::size_of::<FxLayer>() <= 600 * 1024,
        "2,400 FxLayers take {} bytes",
        2_400 * std::mem::size_of::<FxLayer>()
    );
}

#[test]
fn motion_blur_in_place_sample_update_packs_identically() {
    let rest = Rect::new(48.0, 24.0, 48.0, 48.0);
    let shape = Shape::rounded(rest.x, rest.y, rest.w, rest.h, 8.0);
    let src = Rect::new(0.0, 0.0, 160.0, 96.0);
    let p = MotionBlurParams::default();
    let s1 = MotionSamples::from_track(&p, rest, 0.05, 1.0, |t| Pose { x: t * 900.0, ..Default::default() });
    let s2 = MotionSamples::from_track(&p, rest, 0.15, 1.0, |t| Pose { x: t * 1800.0, ..Default::default() });

    let mut reused = Fx::motion_blur(p, s1).on(shape).source(0, src).at(0.05);
    if let Fx::MotionBlur(_, samples) = &mut reused.fx {
        **samples = s2;
    }
    reused.time = 0.15;
    let fresh = Fx::motion_blur(p, s2).on(shape).source(0, src).at(0.15);

    let (k_reused, mut i_reused, b_reused) = reused.pack().unwrap();
    let (k_fresh, mut i_fresh, b_fresh) = fresh.pack().unwrap();
    let (mut xf_reused, mut xf_fresh) = (Vec::new(), Vec::new());
    reused.fill(&mut i_reused, &mut xf_reused, &mut None);
    fresh.fill(&mut i_fresh, &mut xf_fresh, &mut None);

    assert_eq!(k_reused, k_fresh);
    assert_eq!(b_reused, b_fresh);
    assert_eq!(i_reused.to_words(), i_fresh.to_words());
    assert_eq!(xf_reused, xf_fresh);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn clip_wgsl_matches_rune() {
    assert_eq!(
        crate::pipes::CLIP.replace("\r\n", "\n"),
        rune::render::CLIP_WGSL,
        "crates/rune-fx/src/shaders/clip.wgsl drifted from crates/rune-render-core/src/shaders/clip.wgsl; keep them byte-identical"
    );
}

#[test]
fn src_includes_stay_within_crate_root() {
    use std::path::{Component, Path, PathBuf};

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
            .map(|e| e.expect("dir entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    fn escapes_crate_root(rel_dir: &Path, include_path: &str) -> bool {
        let mut depth: isize = rel_dir
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .count() as isize;
        for comp in Path::new(include_path).components() {
            match comp {
                Component::Prefix(_) | Component::RootDir => return true,
                Component::CurDir => {}
                Component::ParentDir => {
                    depth -= 1;
                    if depth < 0 {
                        return true;
                    }
                }
                Component::Normal(_) => depth += 1,
            }
        }
        false
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir.join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_dir, &mut files);
    assert!(!files.is_empty(), "expected Rust sources under {}", src_dir.display());

    let mut violations = Vec::new();
    for file in files {
        let rel_file = file.strip_prefix(manifest_dir).expect("inside manifest dir");
        let rel_dir = rel_file.parent().unwrap_or(Path::new(""));
        let source = std::fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        for macro_name in ["include_str!", "include_bytes!"] {
            let mut rest = source.as_str();
            while let Some(idx) = rest.find(macro_name) {
                rest = &rest[idx + macro_name.len()..];
                let trimmed = rest.trim_start();
                let Some(after_open) = trimmed.strip_prefix('(') else { continue };
                let after_ws = after_open.trim_start();
                let Some(after_quote) = after_ws.strip_prefix('"') else { continue };
                let Some(end_quote) = after_quote.find('"') else { continue };
                let inc_path = &after_quote[..end_quote];
                if escapes_crate_root(rel_dir, inc_path) {
                    violations.push(format!(
                        "{}: {macro_name}(\"{inc_path}\") escapes crate root",
                        rel_file.display()
                    ));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "rune-fx source files must not include files outside the crate root:\n{}",
        violations.join("\n")
    );
}

#[test]
fn warm_mask_deduplicates_and_orders_pairs_across_both_words() {
    use crate::pack::KINDS;
    use crate::pipes::{BLENDS, WARM_SLOTS, WarmMask};

    let mut mask = WarmMask::default();
    assert!(mask.is_empty());
    let mut out = [(0usize, 0usize); WARM_SLOTS];
    assert_eq!(mask.write_pairs(&mut out), 0);

    // Insert unsorted duplicates covering first and last valid slots.
    let last_k = KINDS - 1;
    let last_b = BLENDS - 1;
    for &(k, b) in &[(last_k, last_b), (0, 1), (3, 0), (0, 1), (0, 0), (last_k, last_b), (3, 1)] {
        mask.insert(k, b);
    }
    assert!(!mask.is_empty());
    let n = mask.write_pairs(&mut out);
    assert_eq!(&out[..n], &[(0, 0), (0, 1), (3, 0), (3, 1), (last_k, last_b)]);

    // Cross-word bits (63 and 64) sit in distinct u64 words of the [u64; 2] bitset.
    let cross = WarmMask::from_raw_bits([0, 63, 64, 127, 63]);
    assert_eq!(cross.raw_words(), [1u64 | (1u64 << 63), 1u64 | (1u64 << 63)]);
}

#[test]
fn blue_noise_tile_is_uploaded_once_per_frame_across_multiple_layers() {
    let mut dither = DitherParams::bayer();
    dither.pattern = DitherPattern::BlueNoise;
    let mut data = Vec::new();
    let mut blue_noise = None;

    let layer_a = Fx::fill(dither).on(card()).at(0.25);
    let layer_b = Fx::fill(dither).on(card()).at(0.75);
    let layer_c = Fx::fill(dither).on(card()).at(1.25);

    let (_, mut ia, _) = layer_a.pack().unwrap();
    let (_, mut ib, _) = layer_b.pack().unwrap();
    let (_, mut ic, _) = layer_c.pack().unwrap();

    layer_a.fill(&mut ia, &mut data, &mut blue_noise);
    let len_after_first = data.len();
    let first_offset = blue_noise.expect("blue-noise tile appended");
    assert_eq!(ia.xf[2], first_offset as f32);
    assert_eq!(ia.xf[3], crate::cpu::BLUE_N as f32);

    layer_b.fill(&mut ib, &mut data, &mut blue_noise);
    let len_after_second = data.len();
    layer_c.fill(&mut ic, &mut data, &mut blue_noise);
    let len_after_third = data.len();

    assert_eq!(ib.xf[2], first_offset as f32);
    assert_eq!(ic.xf[2], first_offset as f32);
    let tile_len = crate::cpu::blue_noise().len();
    // Subsequent layers append only their own color stops, never another copy of the tile.
    assert!(len_after_second - len_after_first < tile_len);
    assert!(len_after_third - len_after_second < tile_len);
    assert_eq!(&data[first_offset as usize..first_offset as usize + tile_len], crate::cpu::blue_noise());
}

#[test]
fn plan_blur_weight_defers_pool_allocation_until_fractional_crossfade() {
    use crate::renderer::{BLUR_STATIC_ONE_SLOT, BLUR_STATIC_ZERO_SLOT, BlurWeightPlan, plan_blur_weight};

    let mut weights = Vec::new();
    // Exact endpoints 0.0, -0.0, and 1.0 stay on the tiny static buffer without promoting.
    assert_eq!(
        plan_blur_weight(false, &mut weights, 1.0),
        Some(BlurWeightPlan { slot: BLUR_STATIC_ONE_SLOT, upload: false, promote_pool: false })
    );
    assert_eq!(
        plan_blur_weight(false, &mut weights, 0.0),
        Some(BlurWeightPlan { slot: BLUR_STATIC_ZERO_SLOT, upload: false, promote_pool: false })
    );
    assert_eq!(
        plan_blur_weight(false, &mut weights, -0.0),
        Some(BlurWeightPlan { slot: BLUR_STATIC_ZERO_SLOT, upload: false, promote_pool: false })
    );
    assert!(weights.is_empty());

    // First fractional weight requests promotion and allocates slot 1.
    assert_eq!(
        plan_blur_weight(false, &mut weights, 0.35),
        Some(BlurWeightPlan { slot: 1, upload: true, promote_pool: true })
    );
    // Once promoted, repeated weights reuse their slot and 0.0 uses a dynamic slot in the pool.
    assert_eq!(
        plan_blur_weight(true, &mut weights, 0.35),
        Some(BlurWeightPlan { slot: 1, upload: false, promote_pool: false })
    );
    assert_eq!(
        plan_blur_weight(true, &mut weights, 0.0),
        Some(BlurWeightPlan { slot: 2, upload: true, promote_pool: false })
    );
    assert_eq!(
        plan_blur_weight(true, &mut weights, 1.0),
        Some(BlurWeightPlan { slot: 0, upload: false, promote_pool: false })
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn blur_uniform_pool_is_allocated_lazily_on_first_fractional_crossfade() {
    let Some(gpu) = rune::render::Gpu::test_headless() else { return };
    let mut fx = FxRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8UnormSrgb, FxOptions::default());
    assert!(!fx.has_blur_uniform_buffer(), "no blur buffer before first frosted layer");
    assert!(!fx.has_blur_uniform_pool());

    let bd = gpu
        .device
        .create_texture(&rune_gpu::TextureDescriptor {
            label: Some("fx-lazy-blur-bd"),
            size: rune_gpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default());

    let shape = Shape::rounded(8.0, 8.0, 48.0, 48.0, 8.0);
    // blur_px = 2.0 -> frac = 0.0; blur_px = 4.0 -> frac = 1.0; blur_px = 6.0 -> frac ~ 0.585.
    let layers = [
        Fx::lens(LensParams { frost: 1.0, frost_sigma: 2.0, ..Default::default() }).on(shape),
        Fx::lens(LensParams { frost: 1.0, frost_sigma: 4.0, ..Default::default() }).on(shape),
        Fx::lens(LensParams { frost: 1.0, frost_sigma: 6.0, ..Default::default() }).on(shape),
    ];
    fx.prepare(
        &gpu.device,
        &gpu.queue,
        &FxFrame { viewport: [64, 64], scale: 1.0, layers: &layers, backdrop: None, sources: &[] },
    );
    assert!(fx.has_blur_uniform_buffer(), "static buffer created with pyramid");
    assert!(!fx.has_blur_uniform_pool(), "prepare alone must not allocate 64 KiB pool");

    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(fx.blur_backdrop(&gpu.device, &gpu.queue, &mut enc, &bd, 0));
    assert!(!fx.has_blur_uniform_pool(), "frac == 0.0 must stay on static buffer");
    assert!(fx.blur_backdrop(&gpu.device, &gpu.queue, &mut enc, &bd, 1));
    assert!(!fx.has_blur_uniform_pool(), "frac == 1.0 must stay on static buffer");
    assert!(fx.blur_backdrop(&gpu.device, &gpu.queue, &mut enc, &bd, 2));
    assert!(fx.has_blur_uniform_pool(), "fractional crossfade promotes to 64 KiB pool");
    gpu.queue.submit([enc.finish()]);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prepare_culls_non_finite_geometry_and_skips_idle_blur_pyramid() {
    let Some(gpu) = rune::render::Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    assert_eq!(MaskPyramid::new(&gpu.device, 0, 0).size, [1, 1]);
    assert_eq!(MaskPyramid::new(&gpu.device, 0, 8).size, [1, 8]);

    let mut fx = FxRenderer::new(&gpu.device, fmt, FxOptions::default());
    let shape = Shape::rounded(8.0, 8.0, 32.0, 32.0, 6.0);
    let frosted = Fx::lens(LensParams { frost: 1.0, ..Default::default() }).on(shape);
    let s = fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [0, 64], scale: 1.0, layers: &[frosted.clone()], backdrop: None, sources: &[] });
    assert_eq!((s.drawn, s.culled_offscreen), (0, 1));
    assert!(!fx.has_blur_pyramid(), "zero viewport must not allocate blur pyramid");

    let idle = [frosted.opacity(0.0), Fx::fill(FlutedGlassParams::frosted()).on(shape).opacity(0.0)];
    let s = fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &idle, backdrop: None, sources: &[] });
    assert_eq!((s.drawn, s.culled_idle), (0, 2));
    assert!(!fx.has_blur_pyramid(), "silent frosted layers must not allocate blur pyramid");

    let bad_frost = [
        Fx::fill(FlutedGlassParams { frost: f32::INFINITY, ..FlutedGlassParams::frosted() }).on(shape),
        Fx::fill(FlutedGlassParams { frost: f32::NAN, ..FlutedGlassParams::frosted() }).on(shape),
    ];
    fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &bad_frost, backdrop: None, sources: &[] });
    assert!(!fx.has_blur_pyramid(), "non-finite fluted frost must not allocate blur pyramid");

    let glow = Fx::glow(GlowParams::default()).on(shape);
    let layers = [
        Fx::glow(GlowParams::default()).on(Shape::rounded(f32::NAN, 8.0, 16.0, 16.0, 0.0)),
        Fx::glow(GlowParams::default()).on(Shape::rounded(8.0, 8.0, f32::NAN, 16.0, 0.0)),
        glow.clone(), glow.clone(), glow.clone(), glow.clone(),
    ];
    let slots = [
        FxSlot::default(), FxSlot::default(),
        FxSlot::default().clip([f32::NAN, 0.0, 64.0, 64.0], [0; 4]),
        FxSlot::default().clip([32.0, 0.0, 16.0, 64.0], [0; 4]),
        FxSlot::default().clip([0.0, 0.0, f32::INFINITY, 64.0], [0; 4]),
        FxSlot::default().scale(f32::NAN),
    ];
    let s = fx.prepare_with_slots(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &layers, backdrop: None, sources: &[] }, &slots);
    assert_eq!((s.drawn, s.culled_offscreen), (1, 5));
    assert!((0..5).all(|i| fx.layer_bind_group(i).is_none()) && fx.layer_bind_group(5).is_some());
    for bad_scale in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
        let s = fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: bad_scale, layers: &[glow.clone()], backdrop: None, sources: &[] });
        assert_eq!((s.drawn, s.culled_offscreen), (0, 1), "scale={bad_scale}");
    }

    let target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("fx-draw-guard"),
        size: rune_gpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2,
        format: fmt, usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    }).create_view(&Default::default());
    fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &[glow.clone()], backdrop: None, sources: &[] });
    let draw_noop = |fx: &FxRenderer, origins: &[[f32; 2]]| {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target, depth_slice: None, resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), store: rune_gpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            for &origin in origins {
                fx.draw_layer_in(&mut pass, fmt, origin, 0);
            }
        }
        gpu.queue.submit([enc.finish()]);
    };
    draw_noop(&fx, &[[f32::NAN, 0.0], [0.0, f32::INFINITY]]);
    fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [0, 0], scale: 1.0, layers: &[glow], backdrop: None, sources: &[] });
    draw_noop(&fx, &[[0.0, 0.0]]);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
}

#[test]
fn cpu_effects_and_sim_uniform_stay_finite_on_degenerate_inputs() {
    assert_eq!(cpu::gnoise(f32::NAN, 0.0, 0, 1), 0.0);
    assert_eq!(cpu::gnoise(0.0, f32::INFINITY, 4, 1), 0.0);
    assert_eq!(cpu::gnoise(f32::NEG_INFINITY, f32::NAN, 0, 1), 0.0);
    assert!(cpu::gnoise(f32::MAX, f32::MAX, 0, 1).is_finite());

    let shapes = [
        Shape::rounded(0.0, 0.0, -10.0, -5.0, f32::NAN),
        Shape::rounded(0.0, 0.0, 0.0, 0.0, 0.0),
        Shape::rounded(f32::NAN, f32::INFINITY, f32::MAX, f32::MAX, f32::MAX),
    ];
    let styles = [
        ElectricStyle::Arc { a: [-f32::MAX, 0.0], b: [f32::MAX, 0.0] },
        ElectricStyle::Arc { a: [f32::NAN, 0.0], b: [f32::INFINITY, 10.0] },
        ElectricStyle::Border,
        ElectricStyle::Charged,
    ];
    let mut data = Vec::new();
    for style in styles {
        let ep = ElectricParams {
            style, amplitude: f32::MAX, frequency: f32::INFINITY, speed: f32::NAN,
            glow: f32::INFINITY, forks: 1.0, flicker: f32::NAN, fork_len: -5.0, ..Default::default()
        };
        for shape in shapes {
            for t in [f32::NAN, f32::INFINITY, -f32::MAX, 0.5] {
                data.clear();
                let xf = cpu::electric(&ep, shape, t, 3, false, &mut data);
                assert!(xf.into_iter().all(f32::is_finite), "{style:?} {t}");
                assert!(data.iter().flatten().all(|v| v.is_finite()), "{style:?} {t}");
            }
        }
    }
    let huge = ElectricParams { style: ElectricStyle::Border, amplitude: 1e38, glow: 20.0, ..Default::default() };
    data.clear();
    cpu::electric(&huge, card(), 0.5, 3, false, &mut data);
    assert!(data.iter().flatten().all(|v| v.is_finite()), "blur3 f64 sum at 1e38");
    data.clear();
    cpu::embers(&FireParams::default(), card().rect, 4.0, 0.5, 813_096_354, &mut data);
    cpu::sparkles(&SparkleParams::default(), card().rect, 0.5, 813_096_354, false, &mut data);

    for (t, life, burst) in [(f32::NAN, 1.0, None), (f32::INFINITY, 1.0, None), (0.5, 0.0, None), (0.5, -1.0, None), (0.5, f32::NAN, None), (0.5, 1.0, Some(f32::NAN))] {
        data.clear();
        let sp = SparkleParams { life, burst, ..Default::default() };
        assert_eq!(cpu::sparkles(&sp, card().rect, t, 1, false, &mut data).1, 0.0);
        assert!(data.is_empty());
    }
    let bad_fp = FireParams {
        height: f32::NAN, scale: f32::INFINITY, speed: f32::MAX, intensity: f32::INFINITY,
        embers: 8, ember_rise: f32::INFINITY, ember_size: f32::NAN, ember_life: f32::NAN,
        warp: f32::MAX, swirl: f32::INFINITY, smoke: f32::NAN, ..Default::default()
    };
    for bad_t in [f32::NAN, f32::INFINITY] {
        data.clear();
        assert_eq!(cpu::embers(&bad_fp, card().rect, f32::NAN, bad_t, 1, &mut data).1, 0.0);
    }
    data.clear();
    cpu::embers(&bad_fp, Rect::new(f32::NAN, 0.0, -5.0, 10.0), f32::NAN, 0.5, 1, &mut data);
    assert!(data.iter().flatten().all(|v| v.is_finite()));

    let bad_ap = AuroraParams { scale: f32::NAN, speed: f32::INFINITY, intensity: 1.0, ..Default::default() };
    data.clear();
    cpu::aurora(&bad_ap, Rect::new(f32::NAN, 0.0, f32::INFINITY, 10.0), f32::INFINITY, 1, &mut data);
    assert!(data.iter().flatten().all(|v| v.is_finite()));

    let layer = Fx::fire(bad_fp).on(shapes[2]);
    let u = crate::sim::make_uniform(&layer, &bad_fp, [32, 32], f32::NAN, [f32::NAN, f32::INFINITY]);
    assert!(u.to_rows().into_iter().flatten().all(f32::is_finite));
}

#[test]
fn pack_motion_samples_and_time_helpers_guard_non_finite_inputs() {
    let silent = [
        Fx::glow(GlowParams::default()).on(card()).opacity(f32::NAN),
        Fx::glow(GlowParams { intensity: f32::NAN, ..Default::default() }).on(card()),
        Fx::glow(GlowParams { heat: f32::NAN, ..Default::default() }).on(card()),
        Fx::pulse(PulseParams { intensity: f32::NAN, ..Default::default() }).on(card()),
        Fx::electric(ElectricParams { intensity: f32::NAN, ..Default::default() }).on(card()),
        Fx::fire(FireParams { intensity: f32::NAN, ..Default::default() }).on(card()),
        Fx::distort(DistortParams::HeatHaze { height: 10.0, scale: 10.0, speed: 1.0, amount: f32::NAN, whole_shape: false }).on(card()),
        Fx::distort(DistortParams::Shockwave { at: [0.0; 2], reach: 10.0, width: 2.0, amount: f32::NAN, chroma: 0.0, t0: 0.0, duration: 1.0 }).on(card()),
        Fx::distort(DistortParams::ChromaSplit { offset: [f32::NAN, 0.0], glitch: 0.0, feather: 0.0 }).on(card()),
        Fx::distort(DistortParams::ChromaSplit { offset: [0.0, 0.0], glitch: f32::NAN, feather: 0.0 }).on(card()),
        Fx::shimmer(ShimmerParams { intensity: f32::NAN, base_alpha: f32::NAN, ..Default::default() }).on(card()),
        Fx::sparkles(SparkleParams { intensity: f32::NAN, ..Default::default() }).on(card()),
        Fx::aurora(AuroraParams { intensity: f32::NAN, ..Default::default() }).on(card()),
        Fx::grain(GrainParams { amount: f32::NAN, ..Default::default() }).on(card()),
    ];
    for l in silent {
        assert!(l.pack().is_none() && !l.is_animating(), "{l:?}");
    }
    let bad_windows = [
        Fx::pulse(PulseParams { style: PulseStyle::Ripple { at: [0.0; 2] }, t0: 0.0, duration: 0.0, ..Default::default() }).on(card()).at(-1.0),
        Fx::pulse(PulseParams { style: PulseStyle::Ripple { at: [0.0; 2] }, t0: f32::NAN, duration: 1.0, ..Default::default() }).on(card()),
        Fx::pulse(PulseParams { style: PulseStyle::Ping { from: [0.0; 2], dir: [1.0, 0.0], travel: 10.0 }, t0: 0.0, duration: f32::INFINITY, ..Default::default() }).on(card()).at(0.5),
        Fx::pulse(PulseParams { style: PulseStyle::Ping { from: [0.0; 2], dir: [1.0, 0.0], travel: 10.0 }, t0: 0.0, duration: f32::NAN, ..Default::default() }).on(card()).at(-1.0),
        Fx::pulse(PulseParams { style: PulseStyle::Ping { from: [0.0; 2], dir: [1.0, 0.0], travel: 10.0 }, t0: 0.0, duration: 0.0, repeat: f32::INFINITY, ..Default::default() }).on(card()),
        Fx::electric(ElectricParams { zap: Some(f32::NAN), ..Default::default() }).on(card()).at(0.1),
        Fx::distort(DistortParams::shockwave([0.0; 2], 0.0)).on(card()).at(f32::NAN),
        Fx::distort(DistortParams::Shockwave { at: [0.0; 2], reach: 10.0, width: 2.0, amount: 1.0, chroma: 0.0, t0: 0.0, duration: f32::INFINITY }).on(card()),
        Fx::sparkles(SparkleParams { burst: Some(0.0), life: -0.05, ..Default::default() }).on(card()).at(0.01),
    ];
    for l in bad_windows {
        assert!(l.pack().is_none() && !l.is_animating(), "{l:?}");
    }

    let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    assert_eq!(invert([0.0; 6]), id);
    assert_eq!(invert([f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]), id);
    assert_eq!(invert([1.0, 0.0, 0.0, f32::INFINITY, 0.0, 0.0]), id);
    assert_eq!(invert([1e-8, 0.0, 0.0, 1.0, f32::MAX, 0.0]), id);

    let track = |t: f32| {
        assert!(t.is_finite(), "track received non-finite time {t}");
        Pose { x: t * 100.0, scale: 0.0, opacity: f32::NAN, ..Default::default() }
    };
    let mb_bad = MotionBlurParams { frame_dt: f32::NAN, shutter_angle: f32::INFINITY, px_per_sample: f32::NAN, ..Default::default() };
    let mb_px = MotionBlurParams { px_per_sample: f32::NAN, ..Default::default() };
    let mb_def = MotionBlurParams::default();
    for (p, t, sc) in [(&mb_bad, 1.0, 1.0), (&mb_def, f32::NAN, 1.0), (&mb_def, 1.0, f32::INFINITY), (&mb_px, 1.0, 4.0)] {
        let ms = MotionSamples::from_track(p, card().rect, t, sc, track);
        assert!(ms.count >= 1 && ms.travel_px.is_finite());
        assert!(ms.xforms[..ms.count as usize].iter().flatten().all(|v| v.is_finite()));
    }

    let bad_rgb = Rgb([f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);
    let mut ms = MotionSamples::from_track(&MotionBlurParams::default(), card().rect, f32::NAN, 1.0, track);
    ms.blur = [f32::NAN, f32::INFINITY];
    let live = [
        Fx::glow(GlowParams { color: bad_rgb, radius: f32::NAN, breathe: f32::INFINITY, breathe_period: f32::NAN, reach: f32::INFINITY, ..Default::default() }).on(card()),
        Fx::pulse(PulseParams { style: PulseStyle::Ripple { at: [f32::NAN, 0.0] }, reach: f32::NAN, t0: 0.0, duration: 1.0, ..Default::default() }).on(card()).at(0.5),
        Fx::electric(ElectricParams { style: ElectricStyle::Arc { a: [0.0; 2], b: [f32::NAN, 1.0] }, amplitude: f32::NAN, glow: f32::INFINITY, ..Default::default() }).on(card()),
        Fx::fire(FireParams { height: f32::NAN, ember_life: f32::INFINITY, ..Default::default() }).on(card()),
        Fx::distort(DistortParams::Lens(LensParams { tint: bad_rgb, bevel: f32::NAN, magnification: f32::INFINITY, presence: f32::NAN, ..Default::default() })).on(card()),
        Fx::distort(DistortParams::ChromaSplit { offset: [1.0, f32::NAN], glitch: f32::INFINITY, feather: f32::NAN }).on(card()),
        Fx::motion_blur(MotionBlurParams::default(), ms).on(card()).source(0, Rect::new(f32::NAN, 0.0, f32::INFINITY, 1.0)),
        Fx::shimmer(ShimmerParams { base: bad_rgb, base_alpha: f32::NAN, period: f32::INFINITY, ..Default::default() }).on(card()),
        Fx::sparkles(SparkleParams { color: bad_rgb, margin: f32::NAN, size: f32::INFINITY, ..Default::default() }).on(card()),
        Fx::aurora(AuroraParams { a: bad_rgb, scale: f32::NAN, speed: f32::INFINITY, ..Default::default() }).on(card()),
        Fx::grain(GrainParams { amount: 1.0, fps: f32::NAN, feather: f32::INFINITY }).on(card()),
    ];
    for l in live {
        let (_, i, _) = l.pack().expect("finite-amplitude layer packs");
        let floats = [i.rect, i.shape, i.bounds, i.c0, i.c1, i.c2, i.p0, i.p1, i.p2, i.p3, i.t, i.aux, i.aux2, i.xf, i.clip];
        assert!(floats.into_iter().flatten().all(f32::is_finite), "{l:?} -> {i:?}");
    }

    let mut shots = OneShots::new(usize::MAX / 2 + 1);
    shots.trigger(1.0, 7);
    shots.trigger(f32::NAN, 8);
    shots.trigger(f32::INFINITY, 9);
    assert_eq!(shots.live(1.0, 5.0).map(|(s, _)| s.data).collect::<Vec<_>>(), vec![7]);

    let mut ph = Phase::new(f32::NAN);
    assert!(ph.at(f32::NAN).is_finite());
    ph.set_speed(1.0, 2.0);
    ph.set_speed(f32::NAN, 5.0);
    ph.set_speed(2.0, f32::INFINITY);
    assert_eq!(ph.at(1.0), 0.0);
    assert_eq!(ph.at(2.0), 2.0);

    let mut h = Heat::new(f32::NAN, f32::NAN);
    h.set(f32::NAN, true);
    h.set(0.0, true);
    h.attack = f32::NAN;
    h.cool = f32::INFINITY;
    assert!((0.0..=1.0).contains(&h.at(f32::NAN)));
    assert!(!h.is_active(f32::NAN));
}
