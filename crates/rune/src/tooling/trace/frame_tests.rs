use std::path::PathBuf;

use rune_json::{Value, json};

use crate::tooling::{FrameTiming, Trace};
use crate::{Cx, Env, Runtime};

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

#[test]
fn trace_separates_virtual_video_decode_ms_from_cpu_ms_without_leaking() {
    let view = |_: &(), _: &mut Cx<()>| crate::el().key("stage").size(480.0, 270.0);
    let mut rt = Runtime::new((), view, (480.0, 270.0), Env { scale: 1.0, system_dark: true });
    let tmp = TempFile(std::env::temp_dir().join(format!(
        "rune-trace-decode-ms-{}.jsonl",
        std::process::id()
    )));
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);

        // Frame 0: no virtual decode -> full cpu_ms, decode_ms omitted.
        rt.frame(0.0);
        trace.frame(&mut rt, 0.0, 4.5);

        // Frame 1: virtual decode took 12.25 ms out of 15.0 ms total -> cpu_ms = 2.75, decode_ms = 12.25.
        rt.frame(1.0 / 60.0);
        rt.core_mut().paint.add_video_decode_ms(12.25);
        trace.frame(&mut rt, 16.667, 15.0);

        // Frame 2: next frame with no decode must not inherit frame 1's decode_ms.
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 33.333, 3.25);

        // Frame 3: clock jitter where decode_ms slightly exceeds total cpu_ms clamps cpu_ms to 0.0.
        rt.frame(1.0 / 60.0);
        rt.core_mut().paint.add_video_decode_ms(9.0);
        trace.frame(&mut rt, 50.0, 8.5);
    }

    let text = std::fs::read_to_string(&tmp.0).unwrap();
    let frames: Vec<Value> = text
        .lines()
        .skip(1)
        .map(|line| rune_json::parse_owned(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 4);

    assert_eq!(frames[0]["quality"]["cpu_ms"].as_f64(), Some(4.5));
    assert!(frames[0]["quality"].get("decode_ms").is_none());

    assert!((frames[1]["quality"]["cpu_ms"].as_f64().unwrap() - 2.75).abs() < 1e-9);
    assert!((frames[1]["quality"]["decode_ms"].as_f64().unwrap() - 12.25).abs() < 1e-9);

    assert_eq!(frames[2]["quality"]["cpu_ms"].as_f64(), Some(3.25));
    assert!(frames[2]["quality"].get("decode_ms").is_none());

    assert_eq!(frames[3]["quality"]["cpu_ms"].as_f64(), Some(0.0));
    assert_eq!(frames[3]["quality"]["decode_ms"].as_f64(), Some(9.0));
}

#[test]
fn zero_delta_settle_pass_preserves_and_accumulates_video_decode_ms() {
    let view = |count: &u32, _: &mut Cx<u32>| {
        crate::el()
            .key("stage")
            .size(480.0 + (*count as f32), 270.0)
    };
    let mut rt = Runtime::new(0u32, view, (480.0, 270.0), Env { scale: 1.0, system_dark: true });
    let tmp = TempFile(std::env::temp_dir().join(format!(
        "rune-trace-settle-decode-ms-{}.jsonl",
        std::process::id()
    )));
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);

        // Frame 0: initial pass decodes 7.5 ms, then a zero-delta settle pass runs via
        // `settle_layout_passes` (triggered by a pending state update) without erasing it,
        // and an explicit zero-dt pass adds 2.5 ms -> total 10.0 ms preserved for tracing.
        rt.frame(1.0 / 60.0);
        rt.core_mut().paint.add_video_decode_ms(7.5);
        rt.update(|n, _| *n += 1);
        let (passes, _) = {
            let (core, mut driver) = rt.split_mut();
            core.settle_layout_passes(&mut driver, 4)
        };
        assert_eq!(passes, 1, "settle pass must execute at zero dt");
        rt.frame(0.0);
        rt.core_mut().paint.add_video_decode_ms(2.5);
        trace.frame(&mut rt, 16.667, 14.0);

        // Frame 1: after trace drains decode_ms, a quiet frame + zero-dt settle emit no decode_ms.
        rt.frame(1.0 / 60.0);
        rt.frame(0.0);
        trace.frame(&mut rt, 33.333, 3.0);
    }

    let text = std::fs::read_to_string(&tmp.0).unwrap();
    let frames: Vec<Value> = text
        .lines()
        .skip(1)
        .map(|line| rune_json::parse_owned(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 2);
    assert!((frames[0]["quality"]["decode_ms"].as_f64().unwrap() - 10.0).abs() < 1e-9);
    assert!((frames[0]["quality"]["cpu_ms"].as_f64().unwrap() - 4.0).abs() < 1e-9);
    assert!(frames[1]["quality"].get("decode_ms").is_none());
    assert_eq!(frames[1]["quality"]["cpu_ms"].as_f64(), Some(3.0));
}

#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
fn headless_video_trace_records_decode_ms_and_scales_drawn_size() {
    use crate::{SurfaceFit, Video};

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rgbw.mp4");
    let clip = Video::file(path);
    // Wrap `clip` in a viewport-sized root so root sizing does not override its 32x18 frame-0 size.
    let view = |state: &(Video, f32, f32), _: &mut Cx<(Video, f32, f32)>| {
        crate::el().w_full().h_full().child(
            crate::el()
                .key("clip")
                .size(state.1, state.2)
                .video(&state.0, SurfaceFit::Fit),
        )
    };
    let mut rt = Runtime::new(
        (clip.clone(), 32.0, 18.0),
        view,
        (64.0, 36.0),
        Env { scale: 1.0, system_dark: true },
    );
    let tmp = TempFile(std::env::temp_dir().join(format!(
        "rune-trace-video-decode-{}.jsonl",
        std::process::id()
    )));
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 30.0, 1.0);

        // Frame 0 at 32x18 pt @ 1x -> decodes capped at 32x18 px and records decode_ms.
        let t0 = crate::time::now();
        rt.frame(0.0);
        let ms0 = t0.elapsed().as_secs_f64() * 1000.0;
        trace.frame(&mut rt, 0.0, ms0);
        assert_eq!(clip.surface().latest().expect("frame 0").size, [32, 18]);

        // Frame 1 (paused, same frame index) -> no decode_ms emitted.
        let t1 = crate::time::now();
        rt.frame(0.0);
        let ms1 = t1.elapsed().as_secs_f64() * 1000.0;
        trace.frame(&mut rt, 33.333, ms1);

        // Resize to 64x36 and play to the next frame index -> reconfigures to 64x36 px.
        clip.play();
        rt.update(|s, _| {
            s.1 = 64.0;
            s.2 = 36.0;
        });
        rt.frame(0.0);
        let t2 = crate::time::now();
        rt.frame(0.3);
        let ms2 = t2.elapsed().as_secs_f64() * 1000.0;
        trace.frame(&mut rt, 333.333, ms2);
        assert_eq!(clip.surface().latest().expect("frame 2").size, [64, 36]);
    }

    let text = std::fs::read_to_string(&tmp.0).unwrap();
    let frames: Vec<Value> = text
        .lines()
        .skip(1)
        .map(|line| rune_json::parse_owned(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 3);
    assert!(frames[0]["quality"]["decode_ms"].as_f64().is_some_and(|d| d > 0.0));
    assert!(frames[1]["quality"].get("decode_ms").is_none());
    assert!(frames[2]["quality"]["decode_ms"].as_f64().is_some_and(|d| d > 0.0));
}

#[test]
fn trace_omits_non_finite_target_ms_and_guards_crop_scale() {
    let view = |_: &(), _: &mut Cx<()>| crate::el().key("stage").size(160.0, 90.0);
    let mut rt = Runtime::new((), view, (160.0, 90.0), Env { scale: 1.0, system_dark: true });
    rt.frame(0.0);
    for (i, (scale, expected)) in [
        (0.0_f32, json!([40.0, 20.0])),
        (-2.0, json!([40.0, 20.0])),
        (f32::NAN, json!([40.0, 20.0])),
        (f32::INFINITY, json!([40.0, 20.0])),
        (2.0, json!([20.0, 10.0])),
    ]
    .into_iter()
    .enumerate()
    {
        let tmp = TempFile(std::env::temp_dir().join(format!(
            "rune-trace-non-finite-{i}-{}.jsonl",
            std::process::id()
        )));
        {
            let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);
            trace.crop(Some([40, 20, 80, 40]), scale);
            for target_ms in [Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY), Some(16.5)] {
                trace.frame_timed(&mut rt, 0.0, 1.0, FrameTiming { target_ms, ..Default::default() });
            }
        }
        let text = std::fs::read_to_string(&tmp.0).unwrap();
        let lines: Vec<Value> = text.lines().map(|line| rune_json::parse_owned(line).unwrap()).collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["cropOriginPt"], expected, "scale={scale}");
        assert!(lines[1].get("target_ms").is_none());
        assert!(lines[2].get("target_ms").is_none());
        assert!(lines[3].get("target_ms").is_none());
        assert_eq!(lines[4]["target_ms"].as_f64(), Some(16.5));
    }
}

#[test]
fn trace_reuses_effect_channel_names_and_cleans_up_on_rename_and_unmount() {
    let view = |state: &(Option<&'static str>, f32), _: &mut Cx<(Option<&'static str>, f32)>| {
        let mut root = crate::col().size(160.0, 90.0);
        if let Some(name) = state.0 {
            root = root.child(
                crate::el()
                    .key("card")
                    .trace_name(name)
                    .size(40.0, 40.0)
                    .scale(state.1),
            );
        }
        root
    };
    let mut rt = Runtime::new(
        (Some("alpha"), 1.0_f32),
        view,
        (160.0, 90.0),
        Env { scale: 1.0, system_dark: true },
    );
    let tmp = TempFile(std::env::temp_dir().join(format!(
        "rune-trace-effects-cache-{}.jsonl",
        std::process::id()
    )));
    let card_id = {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);

        rt.frame(0.0);
        trace.frame(&mut rt, 0.0, 1.0);
        assert_eq!(trace.effects.len(), 1);
        let card_id = *trace.effects.keys().next().unwrap();
        let (scale_ptr, blur_ptr) = {
            let entry = trace.effects.get(&card_id).unwrap();
            assert_eq!(entry[0], "alpha.scale");
            assert_eq!(entry[1], "alpha.blur");
            (entry[0].as_ptr().addr(), entry[1].as_ptr().addr())
        };

        // Steady frame (value changes, name holds): cached channel-name buffers stay in place.
        rt.update(|s, tx| {
            s.1 = 1.25;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 16.667, 1.0);
        let entry = trace.effects.get(&card_id).unwrap();
        assert_eq!(entry[0].as_ptr().addr(), scale_ptr);
        assert_eq!(entry[1].as_ptr().addr(), blur_ptr);

        // Rename on the same key: old channels retire and new names register.
        rt.update(|s, tx| {
            s.0 = Some("beta");
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 33.333, 1.0);
        let entry = trace.effects.get(&card_id).unwrap();
        assert_eq!(entry[0], "beta.scale");
        assert_eq!(entry[1], "beta.blur");

        // Unmount: cached effect entry is pruned alongside `states`.
        rt.update(|s, tx| {
            s.0 = None;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 50.0, 1.0);
        assert!(trace.effects.is_empty());
        assert!(trace.states.is_empty());
        card_id
    };

    let text = std::fs::read_to_string(&tmp.0).unwrap();
    let frames: Vec<Value> = text
        .lines()
        .skip(1)
        .map(|line| rune_json::parse_owned(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 4);
    let cm0 = frames[0]["cm"].as_array().unwrap();
    assert_eq!(cm0.len(), 2);
    assert!(cm0.iter().all(|c| c["owner"].as_u64() == Some(u64::from(card_id))));
    assert!(frames[1].get("cm").is_none(), "steady frame must not re-describe channels");
    let cm2 = frames[2]["cm"].as_array().unwrap();
    assert!(cm2.iter().any(|c| c["name"].as_str() == Some("beta.scale")));
    assert!(cm2.iter().any(|c| c["name"].as_str() == Some("beta.blur")));
    assert_eq!(frames[2]["cg"].as_array().unwrap().len(), 2);
    assert_eq!(frames[3]["cg"].as_array().unwrap().len(), 2);
}

#[test]
fn trace_duplicate_effect_names_preserve_last_writer_wins_owner() {
    type Items = Vec<(&'static str, &'static str)>;
    let view = |items: &Items, _: &mut Cx<Items>| {
        let mut root = crate::col().size(160.0, 90.0);
        for &(key, name) in items {
            root = root.child(crate::el().key(key).trace_name(name).size(20.0, 20.0));
        }
        root
    };
    let id_of = |rt: &Runtime<Items>, trace: &Trace, key: &str| -> u32 {
        let path = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
            .path;
        trace.ids[&path]
    };
    let mut rt = Runtime::new(
        vec![("b", "x")],
        view,
        (160.0, 90.0),
        Env { scale: 1.0, system_dark: true },
    );
    let tmp = TempFile(std::env::temp_dir().join(format!(
        "rune-trace-dup-effect-owner-{}.jsonl",
        std::process::id()
    )));
    let (id_a, id_b, id_c) = {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);
        let step = |rt: &mut Runtime<Items>, trace: &mut Trace, t_ms: f64, next: Items| {
            rt.update(|items, tx| {
                *items = next;
                tx.instant();
            });
            rt.frame(1.0 / 60.0);
            trace.frame(rt, t_ms, 1.0);
        };

        // Frame 0: [B("x")] -> owner is B.
        rt.frame(0.0);
        trace.frame(&mut rt, 0.0, 1.0);
        let id_b = id_of(&rt, &trace, "b");
        let b_ptrs = (
            trace.effects[&id_b][0].as_ptr().addr(),
            trace.effects[&id_b][1].as_ptr().addr(),
        );

        // Frame 1: insert A("x") before existing B("x") -> last writer is still B, B reuses names.
        step(&mut rt, &mut trace, 16.667, vec![("a", "x"), ("b", "x")]);
        let id_a = id_of(&rt, &trace, "a");
        assert_eq!(trace.effects[&id_b][0].as_ptr().addr(), b_ptrs.0);
        assert_eq!(trace.effects[&id_b][1].as_ptr().addr(), b_ptrs.1);

        // Frame 2: reorder [A("x"), B("x")] -> [B("x"), A("x")] -> last writer flips to A.
        step(&mut rt, &mut trace, 33.333, vec![("b", "x"), ("a", "x")]);
        assert_eq!(trace.effects[&id_b][0].as_ptr().addr(), b_ptrs.0);
        assert_eq!(trace.effects[&id_b][1].as_ptr().addr(), b_ptrs.1);

        // Frame 3: replace A with C("y") after B("x").
        step(&mut rt, &mut trace, 50.0, vec![("b", "x"), ("c", "y")]);
        let id_c = id_of(&rt, &trace, "c");

        // Frame 4: rename C("y") -> C("x") after B("x") -> last writer becomes C.
        step(&mut rt, &mut trace, 66.667, vec![("b", "x"), ("c", "x")]);

        // Frame 5: move C before B and rename C("x") -> C("y") -> B owns "x".
        step(&mut rt, &mut trace, 83.333, vec![("c", "y"), ("b", "x")]);

        // Frame 6: rename C("y") -> C("x") before B("x") -> last writer remains B.
        step(&mut rt, &mut trace, 100.0, vec![("c", "x"), ("b", "x")]);

        (id_a, id_b, id_c)
    };
    assert_ne!(id_a, id_b);
    assert_ne!(id_b, id_c);
    assert_ne!(id_a, id_c);

    let text = std::fs::read_to_string(&tmp.0).unwrap();
    let frames: Vec<Value> = text
        .lines()
        .skip(1)
        .map(|line| rune_json::parse_owned(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 7);
    let channel_owner = |frame: &Value, name: &str| -> Option<u32> {
        frame.get("cm")?.as_array()?.iter().find_map(|c| {
            (c["name"].as_str() == Some(name)).then(|| c["owner"].as_u64().unwrap() as u32)
        })
    };
    for (idx, expected) in [(0, id_b), (1, id_b), (2, id_a), (4, id_c), (5, id_b), (6, id_b)] {
        assert_eq!(channel_owner(&frames[idx], "x.scale"), Some(expected), "frame {idx} x.scale");
        assert_eq!(channel_owner(&frames[idx], "x.blur"), Some(expected), "frame {idx} x.blur");
    }
    assert_eq!(channel_owner(&frames[3], "y.scale"), Some(id_c));
    assert_eq!(channel_owner(&frames[3], "y.blur"), Some(id_c));
}
