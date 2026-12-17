use super::*;
use crate::tooling::{AppSpec, Args, crop, discovery, headless, record};
use crate::{Cx, El};

fn args(v: &[&str]) -> Args { Args::parse_from(v.iter().map(|v| (*v).into()).collect()) }
fn view(_: &bool, _: &mut Cx<bool>) -> El {
    crate::el().w_full().h_full().child(crate::el().key("target").absolute(7.0, 9.0).size(21.0, 13.0).fill(crate::Color::WHITE))
}
fn spec() -> AppSpec<bool> {
    AppSpec { scenes: &[("Test/Delayed", |_| {})], ..AppSpec::new("capture", (600.0, 160.0), || false, view) }
}
fn app() -> crate::App<bool> {
    crate::App::new(spec()).playground(crate::Playground::new().enabled(true)
        .trigger("Delayed", 'r', "Replay", |_, play| play.after(1.2, |s, _| *s = true))
        .variant("Delayed", "Default", |_| {}))
}
fn dir(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("rune-catalog-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn catalog_capture_args_validate_and_preserve_app_flags() {
    for output in ["--video", "--out", "--strip", "--snap"] {
        let a = args(&[output, "out.mp4", "--crop", "target", "--whole-window"]);
        assert!(a.validate().is_ok());
    }
    let a = args(&["--playground", "Test/Delayed", "--video", "out.mp4", "--stage-only",
        "--fps", "240", "--video-fps", "60", "--seekable", "--until-idle", "0.4",
        "--max-duration", "8", "--clip-out", "clip.json"]);
    assert!(a.headless() && a.seekable && a.stage_only);
    assert_eq!((a.fps, a.video_rate(), a.until_idle, a.max_duration), (240.0, 60.0, Some(0.4), Some(8.0)));
    assert_eq!(args(&["--video", "out.mp4", "--fps", "120"]).video_rate(), 120.0);
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(Args { fps: bad, ..Args::defaults() }.validate().is_err());
        assert!(Args { video: Some("a.mp4".into()), video_fps: Some(bad), ..Args::defaults() }.validate().is_err());
        assert!(Args { max_duration: Some(bad), ..Args::defaults() }.validate().is_err());
    }
    assert!(Args { until_idle: Some(-1.0), ..Args::defaults() }.validate().is_err());
    assert!(Args { seekable: true, ..Args::defaults() }.validate().is_err());
    assert!(Args { crop_key: Some("a".into()), ..Args::defaults() }.validate().is_err());
    assert!(Args { stage_only: true, whole_window: true, ..Args::defaults() }.validate().is_err());
    assert!(args(&["--list-scenes", "--json"]).headless());
    assert_eq!(args(&["--list-stories", "stories.json"]).list_stories, Some(Some("stories.json".into())));
    assert_eq!(args(&["--list-stories", "--json"]).list_stories, Some(None));
}

#[test]
fn catalog_capture_seekable_encoder_keeps_virtual_and_container_rates_separate() {
    let a = args(&["--video", "out.mp4", "--fps", "240", "--video-fps", "60", "--seekable", "--frames", "240"]);
    let timeline = super::super::Timeline::of(&a, &[]).unwrap();
    assert_eq!((timeline.dt, timeline.frames), (1.0 / 240.0, 240));
    let command = record::ffmpeg_args(a.video.as_ref().unwrap(), (22, 14), a.video_rate(), a.seekable).unwrap();
    let value = |key| command[command.iter().position(|s| s == key).unwrap() + 1].as_str();
    for (key, expected) in [("-r", "60"), ("-g", "1"), ("-keyint_min", "1"), ("-sc_threshold", "0"),
        ("-map_metadata", "-1"), ("-preset", "slow"), ("-crf", "22"), ("-movflags", "+faststart"),
        ("-colorspace", "bt709"), ("-s", "22x14")] {
        assert_eq!(value(key), expected);
    }
    assert!(value("-vf").contains("yuv420p"));
    let webm = record::ffmpeg_args(std::path::Path::new("out.webm"), (22, 14), 120.0, true).unwrap();
    assert!(webm.windows(2).any(|w| w == ["-g", "1"]));
    let normal = record::ffmpeg_args(std::path::Path::new("out.mp4"), (22, 14), 60.0, false).unwrap();
    assert!(!normal.contains(&"-g".to_owned()));
}

#[test]
fn catalog_capture_crop_resolves_after_layout_and_pads_even_at_frame_edge() {
    let mut rt = crate::Runtime::new(false, view, (31.0, 23.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    let a = args(&["--video", "out.mp4", "--crop", "target"]);
    assert_eq!(crop::clip_rect(rt.core(), &a, 1.0, (31, 23)).unwrap(), Some([7, 9, 22, 14]));
    assert_eq!(crop::even([2, 3, 1, 1]), [2, 3, 2, 2]);
    let px = vec![255; 3 * 3 * 4];
    let padded = crop::padded(&px, (3, 3), [2, 2, 2, 2]);
    assert_eq!(&padded[..4], &[255; 4]);
    assert_eq!(&padded[4..], &[0; 12]);
    assert!(crop::clip_rect(rt.core(), &args(&["--playground", "--video", "out.mp4"]), 1.0, (31, 23)).unwrap().is_none());
}

#[test]
fn catalog_capture_idle_requires_uninterrupted_rest_and_all_events() {
    let mut stop = IdleStop::default();
    assert!(!stop.frame(0, 0.1, true, true, Some(0.0)));
    assert!(!stop.frame(1, 0.1, true, false, Some(0.2)));
    assert!(!stop.frame(2, 0.1, true, true, Some(0.2)));
    assert!(!stop.frame(3, 0.1, false, true, Some(0.2)));
    assert!(!stop.frame(4, 0.1, true, true, Some(0.2)));
    assert!(!stop.frame(5, 0.1, true, true, Some(0.2)));
    assert!(stop.frame(6, 0.1, true, true, Some(0.2)));
    assert_eq!(stop.idle_at(), Some(4));
    let a = args(&["--until-idle", "0.2", "--max-duration", "1.25", "--fps", "10"]);
    let t = super::super::Timeline::of(&a, &[]).unwrap();
    assert_eq!((t.last_frame, t.frames), (12, 13));
    let capped = args(&["--max-duration", "0.5", "--frames", "1000", "--fps", "10"]);
    assert_eq!(super::super::Timeline::of(&capped, &[]).unwrap().last_frame, 5);
    let implicit = args(&["--until-idle", "0.2", "--fps", "10"]);
    assert_eq!(super::super::Timeline::of(&implicit, &[]).unwrap().last_frame, 300);
}

#[test]
fn catalog_capture_listing_never_initializes_app_state_or_gpu() {
    let mut definition = spec();
    definition.init = || panic!("listing initialized state");
    assert_eq!(discovery::scenes(&definition), json!(["Test/Delayed"]));
    let app = crate::App::new(definition).playground(crate::Playground::new().enabled(true)
        .variant("Delayed", "Small", |_| {})
        .trigger("Delayed", 'r', "Replay", |_, _| {}));
    let dir = dir("list");
    let file = dir.join("stories.json");
    let a = args(&["--list-stories", file.to_str().unwrap()]);
    headless(app, a);
    let listed: Value = rune_json::parse_owned(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(listed[0]["path"], "Test/Delayed");
    assert_eq!(listed[0]["variants"], json!(["Small"]));
    assert_eq!(listed[0]["triggers"], json!([["r", "Replay"]]));
    headless(crate::App::new(AppSpec { init: || panic!("scene listing initialized state"), ..spec() }),
        args(&["--list-scenes", "--json"]));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn catalog_capture_real_loop_waits_for_after_and_writes_cropped_outputs_and_sidecar() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = dir("loop");
    let out = dir.join("frames");
    let strip = dir.join("strip.png");
    let clip = dir.join("clip.json");
    let trace = dir.join("trace.jsonl");
    let snap = dir.join("snap.png");
    let tree = dir.join("tree.json");
    let script = dir.join("script.json");
    std::fs::write(&script, r#"[{"t":0.5,"type":"mark","name":"beat"}]"#).unwrap();
    let a = args(&["--playground", "Test/Delayed", "--crop", "target", "--fps", "10", "--scale", "1",
        "--until-idle", "0.2", "--max-duration", "4", "--out", out.to_str().unwrap(),
        "--strip", strip.to_str().unwrap(), "--clip-out", clip.to_str().unwrap(), "--trace", trace.to_str().unwrap(),
        "--snap", snap.to_str().unwrap(), "--tree", tree.to_str().unwrap(), "--script", script.to_str().unwrap()]);
    headless(app(), a);
    let info: Value = rune_json::parse_owned(&std::fs::read_to_string(&clip).unwrap()).unwrap();
    let n = info["framesWritten"].as_u64().unwrap();
    assert!((15..41).contains(&n), "wait for the 1.2s timer then idle tail: {info}");
    assert!(info["idleAtFrame"].as_u64().unwrap() >= 12);
    assert_eq!(info["pixelSize"], json!([22, 14]));
    assert_eq!(info["cropPx"][2], 22);
    assert_eq!(info["cropPx"][3], 14);
    assert_eq!(info["fps"], 10.0);
    assert_eq!(info["videoFps"], 10.0);
    assert_eq!(info["durationSec"], n as f64 / 10.0);
    assert_eq!(info["marks"], json!([{"name":"beat", "timeSec":0.5, "frame":5}]));
    assert_eq!(info["story"], "Test/Delayed");
    assert!(info["cpuMsP95"].as_f64().unwrap() >= info["cpuMsP50"].as_f64().unwrap());
    assert_eq!(std::fs::read_dir(&out).unwrap().count() as u64, n);
    assert_eq!(crate::tooling::test_png::dimensions(out.join("frame_0000.png")).unwrap(), (22, 14));
    assert_eq!(crate::tooling::test_png::dimensions(&snap).unwrap(), (21, 13));
    let tree: Value = rune_json::parse_owned(&std::fs::read_to_string(tree).unwrap()).unwrap();
    assert!(tree["t"].as_f64().unwrap() < 4.0);
    let trace_text = std::fs::read_to_string(&trace).unwrap();
    let header: Value = rune_json::parse_owned(trace_text.lines().next().unwrap()).unwrap();
    assert_eq!(header["cropPx"], info["cropPx"]);
    assert_eq!(header["cropOriginPt"][0], info["cropPx"][0].as_f64().unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn catalog_capture_continuous_timer_stops_at_cap() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    fn again(_: &mut bool, play: &mut crate::Play<'_, bool>) { play.after(0.2, again); }
    let app = crate::App::new(spec()).playground(crate::Playground::new().enabled(true).trigger("Delayed", 'r', "Replay", again));
    let dir = dir("cap");
    let out = dir.join("frames");
    let clip = dir.join("clip.json");
    headless(app, args(&["--playground", "Test/Delayed", "--fps", "10", "--scale", "1",
        "--out", out.to_str().unwrap(), "--until-idle", "0.1", "--max-duration", "0.5", "--clip-out", clip.to_str().unwrap()]));
    let info: Value = rune_json::parse_owned(&std::fs::read_to_string(clip).unwrap()).unwrap();
    assert_eq!(info["framesWritten"], 6);
    assert_eq!(info["idleAtFrame"], Value::Null);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn catalog_capture_video_has_even_crop_all_keyframes_and_requested_container_rate() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    if !std::process::Command::new("ffprobe").arg("-version").output().is_ok_and(|o| o.status.success()) { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = dir("video");
    for (name, flags, expected) in [
        ("whole", vec![], (600, 160)),
        ("stage", vec!["--stage-only"], (200, 160)),
        ("key", vec!["--crop", "target"], (22, 14)),
    ] {
        let video = dir.join(format!("{name}.mp4"));
        let clip = dir.join(format!("{name}.json"));
        let mut a = vec!["--playground", "Test/Delayed", "--video", video.to_str().unwrap(),
            "--clip-out", clip.to_str().unwrap(), "--scale", "1", "--fps", "240",
            "--video-fps", "60", "--seekable", "--frames", "4"];
        a.extend(flags);
        headless(app(), args(&a));
        let probe = std::process::Command::new("ffprobe").args(["-v", "error", "-select_streams", "v:0",
            "-show_entries", "stream=width,height,r_frame_rate,nb_frames,duration:frame=key_frame",
            "-of", "json"]).arg(&video).output().unwrap();
        assert!(probe.status.success(), "{}", String::from_utf8_lossy(&probe.stderr));
        let v: Value = rune_json::parse_owned(std::str::from_utf8(&probe.stdout).unwrap()).unwrap();
        assert_eq!(v["streams"][0]["width"], expected.0);
        assert_eq!(v["streams"][0]["height"], expected.1);
        assert_eq!(v["streams"][0]["r_frame_rate"], "60/1");
        assert_eq!(v["streams"][0]["nb_frames"], "4");
        assert!(v["frames"].as_array().unwrap().iter().all(|f| f["key_frame"] == 1));
        let meta: Value = rune_json::parse_owned(&std::fs::read_to_string(clip).unwrap()).unwrap();
        assert_eq!(meta["framesWritten"], 4);
        assert_eq!(meta["durationSec"], 4.0 / 60.0);
        assert_eq!(meta["pixelSize"], json!([expected.0, expected.1]));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn catalog_capture_listing_omits_absent_and_disabled_playgrounds_and_creates_parents() {
    for (name, playground) in [("absent", None), ("disabled", Some(crate::Playground::new().enabled(false)))] {
        let mut definition = spec();
        definition.init = || panic!("listing initialized state");
        let mut app = crate::App::new(definition);
        if let Some(playground) = playground { app = app.playground(playground); }
        let dir = dir(name);
        let file = dir.join("nested/stories.json");
        headless(app, args(&["--list-stories", file.to_str().unwrap()]));
        let listed: Value = rune_json::parse_owned(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(listed, json!([]));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn catalog_capture_caps_respect_explicit_checkpoints_and_reject_empty_video() {
    let timeline = |v: &[&str]| super::super::Timeline::of(&args(v), &[]);
    let at = timeline(&["--until-idle", "0", "--at", "40", "--fps", "10"]).unwrap();
    assert_eq!((at.snap_frame, at.last_frame), (400, 400));
    let tree = timeline(&["--until-idle", "0", "--tree", "tree.json", "--tree-at", "45", "--fps", "10"]).unwrap();
    assert_eq!((tree.tree_frames[0].0, tree.last_frame), (450, 450));
    let start = timeline(&["--until-idle", "0", "--start", "40", "--video", "clip.mp4", "--fps", "10"]).unwrap();
    assert_eq!((start.start_frame, start.last_frame, start.frames), (400, 400, 1));
    for (flag, extra) in [("--start", vec![]), ("--at", vec![]), ("--tree-at", vec!["--tree", "tree.json"])] {
        let mut input = vec!["--max-duration", "1", flag, "2"];
        input.extend(extra);
        assert!(timeline(&input).unwrap_err().contains(flag));
    }
    assert!(timeline(&["--video", "clip.mp4", "--frames", "0"]).unwrap_err().contains("at least one frame"));
    assert!(timeline(&["--video", "clip.mp4", "--max-duration", "1", "--start", "2"]).is_err());
    let capped = timeline(&["--max-duration", "0.5", "--frames", "100", "--fps", "10"]).unwrap();
    assert_eq!((capped.frames, capped.snap_frame, capped.last_frame), (6, 5, 5));
    let script = crate::tooling::parse_script(json!([{"t": 40, "type": "mark", "name": "late"}]));
    let marked = args(&["--until-idle", "0", "--at", "mark:late", "--fps", "10"]);
    assert_eq!(super::super::Timeline::of(&marked, &script).unwrap().snap_frame, 400);
    let marked = args(&["--max-duration", "30", "--start", "mark:late"]);
    assert!(super::super::Timeline::of(&marked, &script).unwrap_err().contains("--start"));
}

#[test]
fn catalog_capture_start_waits_for_scripted_target_and_keeps_trace_crop_header() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    fn dynamic_view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut root = crate::el().w_full().h_full()
            .child(crate::el().key("open").size(30.0, 30.0).on_press(|s: &mut bool| *s = true));
        if *open {
            root = root.child(crate::el().key("target").absolute(40.0, 20.0).size(21.0, 13.0).fill(crate::Color::WHITE));
        }
        root
    }
    let dir = dir("late-crop");
    let out = dir.join("frames");
    let trace = dir.join("trace.jsonl");
    let clip = dir.join("clip.json");
    let script = dir.join("script.json");
    std::fs::write(&script, r#"[{"t":0.2,"type":"tap","key":"open"}]"#).unwrap();
    headless(crate::App::new(AppSpec::new("late crop", (100.0, 60.0), || false, dynamic_view)),
        args(&["--start", "0.4", "--frames", "2", "--fps", "10", "--scale", "1",
            "--script", script.to_str().unwrap(), "--crop", "target", "--out", out.to_str().unwrap(),
            "--trace", trace.to_str().unwrap(), "--clip-out", clip.to_str().unwrap()]));
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 2);
    assert_eq!(crate::tooling::test_png::dimensions(out.join("frame_0000.png")).unwrap(), (22, 14));
    let info: Value = rune_json::parse_owned(&std::fs::read_to_string(clip).unwrap()).unwrap();
    assert_eq!(info["cropPx"], json!([40, 20, 22, 14]));
    let text = std::fs::read_to_string(trace).unwrap();
    let lines: Vec<Value> = text.lines().map(|line| rune_json::parse_owned(line).unwrap()).collect();
    assert_eq!(lines[0]["cropPx"], info["cropPx"]);
    assert_eq!(lines[0]["cropOriginPt"], json!([40.0, 20.0]));
    let times: Vec<_> = lines.iter().filter_map(|line| line["t"].as_f64()).collect();
    assert_eq!(times, [400.0, 500.0]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn catalog_capture_early_snapshot_preserves_chrome_and_nested_tree_placement() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = dir("early-snapshot");
    let mut captures = Vec::new();
    for (name, timing) in [("early", vec!["--until-idle", "0"]), ("fixed", vec!["--at", "0.1"])] {
        let snap = dir.join(format!("{name}.png"));
        let tree = dir.join(format!("{name}/sub/tree.json"));
        let app = crate::App::new(AppSpec::new("chrome", (120.0, 60.0), || (), |_, _| {
            crate::el().w_full().h_full().fill(crate::Color::BLACK)
        })).chrome(crate::Chrome { full_size_content: true, traffic_lights: Some((16.0, 12.0)), drag_regions: true });
        app.handle().place(crate::DisplayTarget::Primary,
            crate::OverlayPlacement::Rect { x: 30.0, y: 40.0, width: 120.0, height: 60.0 });
        let mut input = vec!["--snap", snap.to_str().unwrap(), "--tree", tree.to_str().unwrap(),
            "--scale", "1", "--fps", "10", "--chrome"];
        input.extend(timing);
        headless(app, args(&input));
        let tree: Value = rune_json::parse_owned(&std::fs::read_to_string(tree).unwrap()).unwrap();
        assert_eq!(tree["placed"]["frame"], json!([30.0, 40.0, 120.0, 60.0]));
        assert!(tree["t"].as_f64().unwrap() < 1.0);
        captures.push(crate::tooling::test_png::open(snap).unwrap());
    }
    assert_eq!(captures[0], captures[1], "early snapshots use the normal chrome overlay");
    assert!(captures[0].pixels().any(|p| p.0[0] > 200 && p.0[1] < 120 && p.0[2] < 120));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn catalog_capture_idle_waits_for_chained_layout_actions() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    fn chained(s: &usize, _: &mut Cx<usize>) -> El {
        let mut root = crate::el().w_full().h_full();
        for i in 0..=(*s).min(3) {
            root = root.child(crate::el().key(format!("step-{i}")).size(10.0, 10.0)
                .on_drawn_layout(move |s: &mut usize, _| *s = (*s).max(i + 1)));
        }
        root
    }
    let dir = dir("layout-idle");
    let tree = dir.join("tree.json");
    headless(crate::App::new(AppSpec::new("layout chain", (100.0, 60.0), || 0, chained)),
        args(&["--until-idle", "0", "--max-duration", "2", "--fps", "10", "--scale", "1",
            "--tree", tree.to_str().unwrap()]));
    let tree: Value = rune_json::parse_owned(&std::fs::read_to_string(tree).unwrap()).unwrap();
    assert!(tree["elements"].as_array().unwrap().iter().any(|el| el["key"] == "step-3"));
    assert!(tree["t"].as_f64().unwrap() < 2.0, "the chain settles before the cap");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn catalog_capture_idle_includes_queued_handle_updates() {
    let app = crate::App::new(spec());
    let handle = app.handle();
    let mut win = super::super::windows::HostedWindow::from_app(
        "main".into(), app, Default::default(), None, false, &Args::defaults(),
        true, true, 1.0, true, super::super::HeadlessWake::default(),
    ).unwrap();
    for _ in 0..3 { win.app.frame(0.0); }
    win.idle = true;
    assert!(window_idle(&win));
    handle.update(|state, _| *state = true);
    assert!(!win.app.rt().stale(), "queued updates have not yet reached the runtime");
    assert!(win.pending());
    assert!(!window_idle(&win), "a quiet runtime with an undrained handle update is not idle");
}

#[test]
fn stage_flag_sizes_hosted_window_around_playground_columns() {
    let make_app = |widths: Option<(f32, f32)>, enabled: Option<bool>| {
        let mut a = crate::App::new(spec());
        if let Some(on) = enabled {
            let mut pg = crate::Playground::new()
                .enabled(on)
                .stage("Delayed", crate::Stage::Fill);
            if let Some((sb, sd)) = widths {
                pg = pg.widths(move || (sb, sd), |_, _| {});
            }
            a = a.playground(pg);
        }
        a
    };
    let host = |app, options, cli: &[&str], selected: bool, apply_scene: bool, scale: f32| {
        let parsed = args(cli);
        let mut win = super::super::windows::HostedWindow::from_app(
            "main".into(), app, options, None, false, &parsed,
            selected, apply_scene, scale, true, super::super::HeadlessWake::default(),
        ).unwrap();
        win.app.frame(0.0);
        (win, parsed)
    };
    let stage_rect = |win: &super::super::windows::HostedWindow| {
        win.app.rt().elements().into_iter()
            .find(|e| !e.exiting && e.key.as_deref().is_some_and(crate::playground::is_stage))
            .expect("stage element")
            .rect
    };

    // Default column widths (200 + 264 + 2 = 466 pt): 840x900 stage -> 1306x900 window, 1680x1800 px at 2x.
    let (win, a) = host(
        make_app(None, Some(true)),
        Default::default(),
        &["--playground", "Test/Delayed", "--stage", "840x900", "--scale", "2", "--snap", "out.png"],
        true, true, 2.0,
    );
    assert_eq!(win.size, (1306.0, 900.0));
    assert_eq!(stage_rect(&win), [201.0, 0.0, 840.0, 900.0]);
    assert_eq!(crop::snap_rect(win.app.rt(), &a, 2.0, (2612, 1800)).unwrap(), Some([402, 0, 1680, 1800]));

    // --stage-only frames crop to the exact 840x900 stage as well.
    let (win, a) = host(
        make_app(None, Some(true)),
        Default::default(),
        &["--playground", "Test/Delayed", "--stage", "840x900", "--scale", "2", "--stage-only", "--out", "frames"],
        true, true, 2.0,
    );
    assert_eq!(win.size, (1306.0, 900.0));
    assert_eq!(crop::clip_rect(win.app.rt(), &a, 2.0, (2612, 1800)).unwrap(), Some([402, 0, 1680, 1800]));

    // --whole-window keeps the resized window uncropped while the stage inside is still 840x900.
    let (win, a) = host(
        make_app(None, Some(true)),
        Default::default(),
        &["--playground", "Test/Delayed", "--stage", "840x900", "--scale", "2", "--whole-window", "--snap", "out.png"],
        true, true, 2.0,
    );
    assert_eq!(win.size, (1306.0, 900.0));
    assert_eq!(stage_rect(&win), [201.0, 0.0, 840.0, 900.0]);
    assert_eq!(crop::snap_rect(win.app.rt(), &a, 2.0, (2612, 1800)).unwrap(), None);

    // Custom Playground::widths (240 + 310 + 2 = 552 pt): stage stays 840x900 (1680x1800 px at 2x).
    let (win, a) = host(
        make_app(Some((240.0, 310.0)), Some(true)),
        Default::default(),
        &["--playground", "Test/Delayed", "--stage", "840x900", "--scale", "2", "--snap", "out.png"],
        true, true, 2.0,
    );
    assert_eq!(win.size, (1392.0, 900.0));
    assert_eq!(stage_rect(&win), [241.0, 0.0, 840.0, 900.0]);
    assert_eq!(crop::snap_rect(win.app.rt(), &a, 2.0, (2784, 1800)).unwrap(), Some([482, 0, 1680, 1800]));

    // Narrow stage (< STAGE_MIN = 200 pt): columns clamp to (150, 180) and stage stays exact 120x200.
    let (win, a) = host(
        make_app(Some((240.0, 310.0)), Some(true)),
        Default::default(),
        &["--playground", "Test/Delayed", "--stage", "120x200", "--scale", "2", "--snap", "out.png"],
        true, true, 2.0,
    );
    assert_eq!(win.size, (452.0, 200.0));
    assert_eq!(stage_rect(&win), [151.0, 0.0, 120.0, 200.0]);
    assert_eq!(crop::snap_rect(win.app.rt(), &a, 2.0, (904, 400)).unwrap(), Some([302, 0, 240, 400]));

    // --stage overrides WindowOptions::physical_size, matching --size.
    let opts = { let mut __o: crate::WindowOptions = Default::default(); __o.physical_size = Some((1000, 1000)); __o };
    let (win, _) = host(
        make_app(None, Some(true)),
        opts,
        &["--playground", "Test/Delayed", "--stage", "840x900", "--scale", "2", "--snap", "out.png"],
        true, true, 2.0,
    );
    assert_eq!(win.size, (1306.0, 900.0));

    // Absent and disabled playgrounds keep the window's own size.
    for enabled in [None, Some(false)] {
        let (win, _) = host(
            make_app(None, enabled),
            Default::default(),
            &["--playground", "Test/Delayed", "--stage", "840x900", "--snap", "out.png"],
            true, true, 2.0,
        );
        assert_eq!(win.size, (600.0, 160.0));
    }

    // Non-selected and non-scene windows do not inherit --stage.
    for (selected, apply_scene) in [(false, true), (true, false), (false, false)] {
        let (win, _) = host(
            make_app(None, Some(true)),
            Default::default(),
            &["--playground", "Test/Delayed", "--stage", "840x900", "--snap", "out.png"],
            selected, apply_scene, 2.0,
        );
        assert_eq!(win.size, (600.0, 160.0));
    }

    // Legacy --size remains backward-compatible.
    let (win, a) = host(
        make_app(None, Some(true)),
        Default::default(),
        &["--playground", "Test/Delayed", "--size", "1306x900", "--scale", "2", "--snap", "out.png"],
        true, true, 2.0,
    );
    assert_eq!(win.size, (1306.0, 900.0));
    assert_eq!(crop::snap_rect(win.app.rt(), &a, 2.0, (2612, 1800)).unwrap(), Some([402, 0, 1680, 1800]));
}