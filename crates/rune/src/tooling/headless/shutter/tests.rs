use super::*;
use crate::tooling::{Args, HeadlessStepperConfig};

#[test]
fn shutter_cli_parsing_and_validation() {
    assert_eq!(Shutter::default(), Shutter { samples: 1, angle: DEFAULT_SHUTTER_ANGLE });
    assert!(!Shutter::default().is_active());
    assert!(Shutter::samples(2).is_active());

    assert_eq!(Shutter::parse("1").unwrap(), Shutter { samples: 1, angle: 180.0 });
    assert_eq!(Shutter::parse("8").unwrap(), Shutter { samples: 8, angle: 180.0 });
    assert_eq!(Shutter::parse("8:360").unwrap(), Shutter { samples: 8, angle: 360.0 });
    assert_eq!(Shutter::parse("4:90.5").unwrap(), Shutter { samples: 4, angle: 90.5 });
    assert_eq!(Shutter::parse("64:360").unwrap(), Shutter { samples: 64, angle: 360.0 });
    assert_eq!(Shutter::parse(" 16 : 180 ").unwrap(), Shutter { samples: 16, angle: 180.0 });

    for bad in [
        "",
        "0",
        "65",
        "99999999999999999999999",
        "-4",
        "4.5",
        "abc",
        "8:",
        ":180",
        "8:0",
        "8:-90",
        "8:360.1",
        "8:nan",
        "8:inf",
        "8:180:90",
    ] {
        assert!(Shutter::parse(bad).is_err(), "expected error for {bad:?}");
    }

    let ok = Args::try_parse_from(
        ["--video", "out.mp4", "--fps", "24", "--shutter", "8:360"].map(String::from).to_vec(),
    )
    .expect("valid --shutter args");
    assert_eq!(ok.0.shutter, Some(Shutter::new(8, 360.0)));

    let ok_snap = Args::try_parse_from(
        ["--snap", "out.png", "--shutter", "4"].map(String::from).to_vec(),
    )
    .expect("valid --shutter with --snap");
    assert_eq!(ok_snap.0.shutter, Some(Shutter::samples(4)));

    for bad_cli in [
        vec!["--shutter", "0", "--snap", "out.png"],
        vec!["--shutter", "65", "--snap", "out.png"],
        vec!["--shutter", "8:0", "--snap", "out.png"],
        vec!["--shutter", "8:361", "--snap", "out.png"],
        vec!["--shutter", "4", "--native", "--trace", "t.jsonl"],
        vec!["--shutter", "4", "--desktop", "bg.png", "--snap", "out.png"],
        vec!["--shutter", "4", "--plan", "plan.json"],
        vec!["--shutter", "4", "--inspect-socket", "inspect.sock"],
    ] {
        let argv: Vec<String> = bad_cli.iter().map(|s| (*s).to_owned()).collect();
        assert!(Args::try_parse_from(argv).is_err(), "expected CLI error for {bad_cli:?}");
    }

    assert!(HeadlessStepperConfig::default().shutter(Shutter::samples(1)).validate().is_ok());
    assert!(HeadlessStepperConfig::default().shutter(Shutter::new(8, 360.0)).validate().is_ok());
    for bad in [
        Shutter::samples(0),
        Shutter::samples(MAX_SHUTTER_SAMPLES + 1),
        Shutter::new(4, 0.0),
        Shutter::new(4, -10.0),
        Shutter::new(4, 360.1),
        Shutter::new(4, f64::NAN),
        Shutter::new(4, f64::INFINITY),
    ] {
        assert!(HeadlessStepperConfig::default().shutter(bad).validate().is_err(), "expected invalid {bad:?}");
    }
}

#[test]
fn shutter_linear_light_vs_naive_srgb_averaging() {
    let mut acc = ShutterAccumulator::new();

    // 1 white subframe + 7 black subframes => linear 1/8 = 0.125 => sRGB ~99 (NOT naive 32).
    acc.begin(2, 1);
    acc.accumulate_raw(
        &[255, 255, 255, 255, 0, 0, 0, 255],
        rune_gpu::TextureFormat::Rgba8Unorm,
        true,
        true,
    );
    for _ in 0..7 {
        acc.accumulate_raw(
            &[0, 0, 0, 255, 0, 0, 0, 255],
            rune_gpu::TextureFormat::Rgba8Unorm,
            true,
            true,
        );
    }
    let out = acc.resolve_srgb_rgba8();
    let expected_srgb = (crate::color::srgb_encode(0.125) * 255.0).round() as u8;
    assert_eq!(expected_srgb, 99);
    assert_eq!(&out[0..4], &[99, 99, 99, 255], "1/8 in linear light encodes to sRGB 99, not naive 32");
    assert_eq!(&out[4..8], &[0, 0, 0, 255]);

    // 1 white + 1 black => linear 0.5 => sRGB 188 (NOT naive 128).
    acc.begin(1, 1);
    acc.accumulate_raw(&[255, 255, 255, 255], rune_gpu::TextureFormat::Rgba8UnormSrgb, true, false);
    acc.accumulate_raw(&[0, 0, 0, 255], rune_gpu::TextureFormat::Rgba8UnormSrgb, true, false);
    assert_eq!(acc.resolve_srgb_rgba8(), vec![188, 188, 188, 255]);

    // BGRA8 swaps R and B accurately in linear light.
    acc.begin(1, 1);
    acc.accumulate_raw(&[0, 0, 255, 255], rune_gpu::TextureFormat::Bgra8Unorm, true, true); // red in BGRA
    acc.accumulate_raw(&[0, 0, 0, 255], rune_gpu::TextureFormat::Bgra8Unorm, true, true);
    assert_eq!(acc.resolve_srgb_rgba8(), vec![188, 0, 0, 255]);

    // Rgba16Float preserves HDR values unclamped in linear accumulation (2.0 + 0.0 -> 1.0).
    let mut f16_two = Vec::new();
    for v in [2.0f32, 0.5, 0.0, 1.0] {
        f16_two.extend_from_slice(&f32_to_f16_bits(v).to_le_bytes());
    }
    let mut f16_zero = Vec::new();
    for v in [0.0f32, 0.0, 0.0, 1.0] {
        f16_zero.extend_from_slice(&f32_to_f16_bits(v).to_le_bytes());
    }
    acc.begin(1, 1);
    acc.accumulate_raw(&f16_two, rune_gpu::TextureFormat::Rgba16Float, true, false);
    acc.accumulate_raw(&f16_zero, rune_gpu::TextureFormat::Rgba16Float, true, false);
    let lin = acc.resolve_linear_f32(true);
    assert!((lin[0] - 1.0).abs() < 1e-3, "HDR 2.0 + 0.0 must average to 1.0 linear, got {}", lin[0]);
    assert!((lin[1] - 0.25).abs() < 1e-3, "got {}", lin[1]);
    assert_eq!(acc.resolve_srgb_rgba8()[0], 255);
}

#[test]
fn shutter_accumulator_roundtrip_identity_and_memory_reuse() {
    let mut acc = ShutterAccumulator::new();

    // Every 8-bit sRGB value round-trips bit-for-bit across any sample count.
    let mut row = Vec::with_capacity(256 * 4);
    for v in 0u8..=255 {
        row.extend_from_slice(&[v, v, v, 255]);
    }
    for samples in [1u32, 2, 8, 16, 64] {
        acc.begin(256, 1);
        for _ in 0..samples {
            acc.accumulate_raw(&row, rune_gpu::TextureFormat::Rgba8Unorm, true, true);
        }
        assert_eq!(acc.resolve_srgb_rgba8(), row, "identity failed for samples={samples}");
    }

    // Reusing one accumulator across many frames keeps capacity constant.
    acc.begin(64, 32);
    let cap0 = acc.capacity();
    assert!(cap0 >= 64 * 32 * 4);
    let frame = vec![128u8; 64 * 32 * 4];
    for _ in 0..50 {
        acc.begin(64, 32);
        acc.accumulate_raw(&frame, rune_gpu::TextureFormat::Rgba8Unorm, true, true);
        assert_eq!(acc.capacity(), cap0, "accumulator must reuse its Vec<f32> without reallocating");
    }
}

#[test]
fn shutter_alpha_premultiplied_averaging_no_dark_fringe() {
    let mut acc = ShutterAccumulator::new();

    // 1 subframe of opaque white + 7 subframes of fully transparent (straight alpha input):
    // premultiplied linear average gives premul=(1/8,1/8,1/8,1/8) -> straight=(1,1,1,1/8) = [255,255,255,32].
    acc.begin(2, 1);
    acc.accumulate_raw(
        &[255, 255, 255, 255, 0, 0, 0, 0],
        rune_gpu::TextureFormat::Rgba8Unorm,
        false,
        true,
    );
    for _ in 0..7 {
        acc.accumulate_raw(
            &[0, 0, 0, 0, 0, 0, 0, 0],
            rune_gpu::TextureFormat::Rgba8Unorm,
            false,
            true,
        );
    }
    let out = acc.resolve_srgb_rgba8();
    assert_eq!(&out[0..4], &[255, 255, 255, 32], "moving white over transparent must keep white RGB without dark fringe");
    assert_eq!(&out[4..8], &[0, 0, 0, 0], "fully transparent pixels must stay zero with no NaN");

    // Mixed semi-transparent red + blue averages cleanly to straight purple with preserved alpha.
    acc.begin(1, 1);
    acc.accumulate_raw(&[255, 0, 0, 128], rune_gpu::TextureFormat::Rgba8Unorm, false, true);
    acc.accumulate_raw(&[0, 0, 255, 128], rune_gpu::TextureFormat::Rgba8Unorm, false, true);
    let mixed = acc.resolve_srgb_rgba8();
    assert_eq!(mixed, vec![188, 0, 188, 128]);
}

#[test]
fn shutter_zero_clock_drift_and_strict_monotonicity() {
    for (fps, shutter) in [
        (30.0, Shutter::new(8, 360.0)),
        (24.0, Shutter::new(4, 180.0)),
        (60.0, Shutter::new(16, 90.0)),
    ] {
        let frac = shutter.exposure_fraction();
        let expected_sub_dt = frac / f64::from(shutter.samples) / fps;
        let mut prev = 0.0;
        for k in 0u64..120 {
            let frame_start = k as f64 / fps;
            let frame_end = (k + 1) as f64 / fps;
            for sub in 0..shutter.samples {
                let t = shutter.sample_time(k, sub, fps);
                assert!(t > prev, "timestamps must be strictly monotonic at k={k}, sub={sub}");
                assert!(t > frame_start && t < frame_end, "subframe must stay strictly inside frame interval");
                if sub > 0 {
                    assert!(
                        ((t - prev) - expected_sub_dt).abs() < 1e-12,
                        "substep delta drifted: got {}, want {expected_sub_dt}",
                        t - prev
                    );
                }
                prev = t;
            }
        }

        // Verify zero cumulative drift at frame 100,000 (~1 hour at 30 fps).
        let k_far = 100_000u64;
        let t_far = shutter.sample_time(k_far, 0, fps);
        let expected_far = (k_far as f64 + 0.5 / f64::from(shutter.samples) * frac) / fps;
        assert!((t_far - expected_far).abs() < 1e-11, "clock drift at k={k_far}: {t_far} vs {expected_far}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shutter_headless_moving_bar_linear_streak_and_n1_identity() {
    use std::sync::{Arc, Mutex};
    use crate::tooling::{CapturedFrame, headless};
    use crate::{App, AppSpec, Color, Cx, El, Tx, el};

    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();

    fn poll_bar(x: &mut f32, t: f64, _: &mut Tx) -> bool {
        let next = (t * 240.0).floor() as f32;
        if (*x - next).abs() > f32::EPSILON {
            *x = next;
            true
        } else {
            false
        }
    }

    fn view_bar(x: &f32, _: &mut Cx<f32>) -> El {
        el().w_full().h_full().fill(Color::BLACK).child(
            el().key("bar").absolute(*x, 0.0).size(1.0, 8.0).fill(Color::WHITE),
        )
    }

    let capture = |extra_args: &[&str]| -> Vec<CapturedFrame> {
        let frames: Arc<Mutex<Vec<CapturedFrame>>> = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::clone(&frames);
        let mut spec = AppSpec::new("shutter-bar", (32.0, 8.0), || -1.0f32, view_bar);
        spec.poll = Some(poll_bar);
        let app = App::new(spec).on_captured_frame(move |frame| {
            slot.lock().unwrap().push(frame);
            Ok(())
        });
        let mut argv: Vec<String> = ["--fps", "30", "--scale", "1", "--frames", "2"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        argv.extend(extra_args.iter().map(|s| (*s).to_owned()));
        let (args, _) = Args::try_parse_from(argv).expect("parse args");
        headless(app, args);
        Arc::try_unwrap(frames).unwrap().into_inner().unwrap()
    };

    // --shutter 8:360 at 30 fps moves 1 px per subframe (240 px/s):
    // frame 0 smears across x=0..8 with linear luminance 1/8 (sRGB ~99); frame 1 across x=8..16.
    let blurred = capture(&["--shutter", "8:360"]);
    assert_eq!(blurred.len(), 2, "subframes must not be counted as captured frames");
    assert_eq!((blurred[0].index, blurred[1].index), (0, 1));
    assert!((blurred[0].time_s - 0.0).abs() < 1e-9);
    assert!((blurred[1].time_s - 1.0 / 30.0).abs() < 1e-9);

    let px = |frame: &CapturedFrame, x: usize, y: usize| -> [u8; 4] {
        let i = (y * frame.width as usize + x) * 4;
        [frame.rgba[i], frame.rgba[i + 1], frame.rgba[i + 2], frame.rgba[i + 3]]
    };
    for x in 0..8 {
        let p = px(&blurred[0], x, 4);
        assert!(
            (97..=101).contains(&p[0]) && p[0] == p[1] && p[1] == p[2] && p[3] == 255,
            "frame 0 streak pixel x={x} should be linear 1/8 (~99 sRGB), got {p:?}"
        );
    }
    for x in 8..32 {
        assert_eq!(px(&blurred[0], x, 4), [0, 0, 0, 255], "frame 0 x={x} outside streak must be black");
    }
    for x in 8..16 {
        let p = px(&blurred[1], x, 4);
        assert!(
            (97..=101).contains(&p[0]) && p[0] == p[1] && p[1] == p[2] && p[3] == 255,
            "frame 1 streak pixel x={x} should be linear 1/8 (~99 sRGB), got {p:?}"
        );
    }
    for x in (0..8).chain(16..32) {
        assert_eq!(px(&blurred[1], x, 4), [0, 0, 0, 255], "frame 1 x={x} outside streak must be black");
    }

    // --shutter 1 reproduces the default single-sample path bit for bit.
    let baseline = capture(&[]);
    let shutter_one = capture(&["--shutter", "1"]);
    assert_eq!(shutter_one, baseline, "--shutter 1 must match default capture bit for bit");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shutter_stepper_moving_bar_linear_and_rgba16f() {
    use crate::tooling::{HeadlessPixelFormat, HeadlessStepper};
    use crate::{App, AppSpec, Color, Cx, El, Tx, el};

    if !crate::render::Gpu::test_adapter_available() {
        return;
    }

    fn poll_bar(x: &mut f32, t: f64, _: &mut Tx) -> bool {
        let next = (t * 240.0).floor() as f32;
        if (*x - next).abs() > f32::EPSILON {
            *x = next;
            true
        } else {
            false
        }
    }

    fn view_bar(x: &f32, _: &mut Cx<f32>) -> El {
        el().w_full().h_full().fill(Color::BLACK).child(
            el().key("bar").absolute(*x, 0.0).size(1.0, 8.0).fill(Color::WHITE),
        )
    }

    let make_app = || {
        let mut spec = AppSpec::new("stepper-shutter", (32.0, 8.0), || -1.0f32, view_bar);
        spec.poll = Some(poll_bar);
        App::new(spec)
    };

    for fmt in [HeadlessPixelFormat::SrgbRgba8, HeadlessPixelFormat::LinearRgba16F] {
        let mut stepper = HeadlessStepper::new(
            make_app(),
            HeadlessStepperConfig::default()
                .fps(30.0)
                .scale(1.0)
                .pixel_format(fmt)
                .shutter(Shutter::new(8, 360.0)),
        )
        .expect("stepper init");

        let t0 = stepper.step_frame().expect("step frame 0");
        assert_eq!(t0.frame_index, 0);
        assert!((t0.time_s - 0.0).abs() < 1e-9);
        assert_eq!(stepper.frame_index(), 0);
        assert!((stepper.time_s() - 0.0).abs() < 1e-9);

        let rgba0 = stepper.read_rgba_buffer().expect("read rgba 0");
        let lin0 = stepper.read_linear_rgba_buffer().expect("read linear 0");
        for x in 0..8 {
            let p = rgba0.pixel(x, 4).unwrap();
            assert!((97..=101).contains(&p[0]), "{fmt:?} x={x} srgb={p:?}");
            let lp = lin0.pixel(x, 4).unwrap();
            assert!((lp[0] - 0.125).abs() < 0.01, "{fmt:?} x={x} linear={lp:?}");
        }
        assert_eq!(rgba0.pixel(8, 4).unwrap(), [0, 0, 0, 255]);

        let t1 = stepper.step_frame().expect("step frame 1");
        assert_eq!(t1.frame_index, 1);
        assert!((t1.time_s - 1.0 / 30.0).abs() < 1e-9);
        let rgba1 = stepper.read_rgba_buffer().expect("read rgba 1");
        for x in 8..16 {
            let p = rgba1.pixel(x, 4).unwrap();
            assert!((97..=101).contains(&p[0]), "{fmt:?} frame 1 x={x} srgb={p:?}");
        }
        assert_eq!(rgba1.pixel(0, 4).unwrap(), [0, 0, 0, 255]);
    }

    // Shutter::samples(1) matches shutter: None bit for bit.
    let mut base = HeadlessStepper::new(make_app(), HeadlessStepperConfig::default().fps(30.0).scale(1.0)).unwrap();
    let mut one = HeadlessStepper::new(
        make_app(),
        HeadlessStepperConfig::default().fps(30.0).scale(1.0).shutter(Shutter::samples(1)),
    )
    .unwrap();
    assert_eq!(base.step_frame().unwrap().frame_index, 0);
    assert_eq!(one.step_frame().unwrap().frame_index, 0);
    assert_eq!(one.read_rgba_buffer().unwrap(), base.read_rgba_buffer().unwrap());
}