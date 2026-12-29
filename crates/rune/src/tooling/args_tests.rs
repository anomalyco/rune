use std::collections::HashSet;
use std::path::PathBuf;

use super::args::{Args, ArgsParseExt as _, HELP, RELAUNCH_DROPS, decode_argv};
use super::flags::{FlagId, FlagValue, flag_names, flags, flags_for, lookup_flag};

fn vec_s(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn release_without_tooling_leaves_process_args_untouched() {
    let raw = vec_s(&["--snap", "out.png", "--size", "800x600", "--native", "--trace", "t.jsonl", "--doc", "a.txt"]);
    let (args, extra) = Args::parse_process_argv(raw.clone(), false);
    assert!(!args.headless());
    assert!(args.snap.is_none());
    assert!(args.size.is_none());
    assert!(args.trace.is_none());
    assert!(!args.native);
    assert_eq!(args.fps, 60.0);
    assert_eq!(args.every, 1);
    assert_eq!(args.cols, 10);
    assert_eq!(args.cpu_boot_threads, 6);
    assert_eq!(extra, raw);
}

#[test]
fn release_without_tooling_does_not_exit_on_help_or_malformed_flags() {
    let raw = vec_s(&["--help", "-h", "--size", "large", "--snap"]);
    let (args, extra) = Args::parse_process_argv(raw.clone(), false);
    assert!(!args.headless());
    assert_eq!(extra, raw);
}

#[test]
fn with_tooling_parses_rune_flags_and_keeps_extras() {
    let raw = vec_s(&["--size", "800x600", "--snap", "out.png", "--doc", "a.txt"]);
    let (args, extra) = Args::parse_process_argv(raw, true);
    assert!(args.headless());
    assert_eq!(args.size, Some((800.0, 600.0)));
    assert_eq!(args.snap, Some(PathBuf::from("out.png")));
    assert_eq!(extra, vec_s(&["--doc", "a.txt"]));
}

#[test]
fn explicit_parse_from_still_parses_flags() {
    let (args, extra) = Args::try_parse_from(vec_s(&["--size", "640x480", "--theme", "light", "--doc", "b.txt"]))
        .unwrap_or_else(|e| panic!("expected valid explicit args: {}", e.message()));
    assert_eq!(args.size, Some((640.0, 480.0)));
    assert_eq!(args.theme.as_deref(), Some("light"));
    assert_eq!(extra, vec_s(&["--doc", "b.txt"]));
}

#[test]
fn settle_flag_requires_capture_target() {
    for argv in [
        &["--snap", "out.png", "--settle"][..],
        &["--tree", "out.json", "--settle"][..],
        &["--snap", "out.png", "--tree", "out.json", "--settle"][..],
        &["--video", "out.mp4", "--settle"][..],
        &["--video", "out.mp4", "--frames", "4", "--settle"][..],
        &["--out", "frames", "--settle"][..],
        &["--out", "frames", "--frames", "4", "--settle"][..],
        &["--strip", "strip.png", "--settle"][..],
        &["--frames", "4", "--settle"][..],
    ] {
        let (parsed, _) = Args::try_parse_from(vec_s(argv))
            .unwrap_or_else(|e| panic!("expected valid headless --settle for {argv:?}: {}", e.message()));
        assert!(parsed.settle && parsed.headless(), "expected valid headless --settle for {argv:?}");
    }

    let (default, _) = Args::try_parse_from(vec_s(&["--snap", "out.png"]))
        .unwrap_or_else(|e| panic!("--snap out.png: {}", e.message()));
    assert!(!default.settle);

    let expected = Err("--settle needs --snap, --tree, --video, --out, --strip or --frames");
    let alone = Args { settle: true, ..Args::defaults() };
    assert_eq!(alone.validate(), expected);
    assert!(Args::try_parse_from(vec_s(&["--settle"])).is_err());

    let with_trace = Args { settle: true, trace: Some(PathBuf::from("t.jsonl")), ..Args::defaults() };
    assert_eq!(with_trace.validate(), expected);
    assert!(Args::try_parse_from(vec_s(&["--settle", "--trace", "t.jsonl"])).is_err());

    let raw = vec_s(&["--snap", "out.png", "--settle"]);
    let (off, extra) = Args::parse_process_argv(raw.clone(), false);
    assert!(!off.settle && !off.headless());
    assert_eq!(extra, raw);
}

#[test]
fn non_utf8_os_args_decode_lossily_without_panicking() {
    #[cfg(windows)]
    let invalid = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[b'a' as u16, 0xD800, b'b' as u16])
    };
    #[cfg(unix)]
    let invalid = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![b'a', 0xFF, b'b'])
    };
    let decoded = decode_argv([std::ffi::OsString::from("--file"), invalid]);
    assert_eq!(decoded[0], "--file");
    assert_eq!(decoded[1], "a�b");
}

#[test]
fn flags_metadata_invariants() {
    assert_eq!(Args::flags(), flags());
    let all = flags_for(true);
    assert!(!all.is_empty());

    let mut names = HashSet::new();
    let mut shorts = HashSet::new();
    for spec in all {
        assert!(spec.name.starts_with("--") && spec.name.len() > 2, "bad flag name: {:?}", spec.name);
        assert!(names.insert(spec.name), "duplicate flag name: {}", spec.name);
        if let Some(short) = spec.short {
            assert!(short.starts_with('-') && !short.starts_with("--") && short.len() == 2, "bad short flag: {short:?}");
            assert!(shorts.insert(short), "duplicate short flag: {short}");
        }
        assert!(!spec.description.is_empty() && spec.description.trim() == spec.description, "bad description on {}", spec.name);
        assert!(!spec.description.contains('\n'), "multi-line description on {}", spec.name);
        match spec.value {
            FlagValue::None => {}
            FlagValue::Required(hint) | FlagValue::Optional(hint) => {
                assert!(!hint.is_empty() && hint.trim() == hint, "bad value hint on {}", spec.name);
            }
            other => panic!("unexpected FlagValue {other:?} on {}", spec.name),
        }
        assert_eq!(spec.repeatable, spec.name == "--crop", "unexpected repeatable on {}", spec.name);
        if spec.name != "--help" && spec.feature.is_none() {
            assert!(HELP.contains(spec.name), "{} is missing from HELP", spec.name);
        }
    }
    for short in &shorts {
        assert!(!names.contains(short), "short flag {short} collides with a long flag");
    }
    for drop_flag in RELAUNCH_DROPS {
        assert!(all.iter().any(|spec| spec.name == *drop_flag), "RELAUNCH_DROPS entry {drop_flag} missing from flags()");
    }
}

#[test]
fn experimental_flags_are_identified_in_metadata_and_help() {
    let experimental = [
        "--stage-only", "--seekable", "--video-fps", "--until-idle",
        "--max-duration", "--clip-out", "--json", "--list-stories",
        "--inspect-socket", "--inspect-background",
    ];
    let all = flags_for(true);
    for name in experimental {
        assert!(all.iter().any(|spec| spec.name == name), "missing experimental flag {name}");
    }
    let (regular_help, experimental_help) = HELP.split_once("Experimental flags (subject to change):")
        .expect("help must label experimental flags as subject to change");
    let listed: Vec<_> = experimental_help.lines()
        .filter_map(|line| line.split_whitespace().next().filter(|word| word.starts_with("--")))
        .collect();
    assert_eq!(listed, experimental);
    for spec in all {
        assert_eq!(spec.experimental, experimental.contains(&spec.name), "incorrect status for {}", spec.name);
        if spec.experimental {
            assert!(!regular_help.contains(spec.name), "{} appears outside experimental help", spec.name);
        }
    }
}

#[test]
fn flags_and_parser_stay_synchronized() {
    struct TempFile(PathBuf);
    impl Drop for TempFile {
        fn drop(&mut self) {
            // Best-effort temp file cleanup on drop.
            std::fs::remove_file(&self.0).ok();
        }
    }
    let script_path = std::env::temp_dir().join(format!("rune-args-flags-test-{}.json", std::process::id()));
    std::fs::write(&script_path, "[]").unwrap();
    let _guard = TempFile(script_path.clone());
    let script_str = script_path.to_string_lossy().into_owned();

    let sample_for = |name: &str| -> (Vec<&'static str>, Option<&str>) {
        match name {
            "--snap" | "--strip" | "--desktop" => (vec![], Some("out.png")),
            "--plan" => (vec![], Some("plan.json")),
            "--snap-on-patch" => (vec![], Some("patch.png")),
            "--hot-control" => (vec![], Some("control.json")),
            "--scene" => (vec![], Some("default")),
            "--playground" => (vec![], Some("Story")),
            "--variant" => (vec!["--playground"], Some("1")),
            "--whole-window" => (vec!["--playground", "--snap", "out.png"], None),
            "--settle" => (vec!["--snap", "out.png"], None),
            "--at" | "--start" => (vec![], Some("0.5")),
            "--size" => (vec![], Some("800x600")),
            "--stage" => (vec!["--playground"], Some("840x900")),
            "--scale" => (vec![], Some("2")),
            "--theme" => (vec![], Some("dark")),
            "--prefer" => (vec![], Some("reduce-motion")),
            "--text-scale" => (vec![], Some("1.3")),
            "--scroll-bars" => (vec![], Some("always")),
            "--font-smoothing" => (vec![], Some("off")),
            "--script" => (vec![], Some("script.json")),
            "--frames" | "--every" | "--cols" | "--cpu-boot-threads" => (vec![], Some("4")),
            "--fps" => (vec![], Some("60")),
            "--shutter" => (vec![], Some("8:180")),
            "--video-fps" => (vec!["--video", "out.mp4"], Some("60")),
            "--seekable" => (vec!["--video", "out.mp4"], None),
            "--until-idle" | "--max-duration" => (vec![], Some("0.5")),
            "--clip-out" | "--list-stories" => (vec![], Some("clip.json")),
            "--stage-only" => (vec!["--playground", "--video", "out.mp4"], None),
            "--out" => (vec![], Some("frames")),
            "--video" => (vec![], Some("out.mp4")),
            "--codec" => (vec!["--video", "out.mp4"], Some("hevc")),
            "--prores" => (vec!["--video", "out.mov"], Some("4444xq")),
            "--crf" => (vec!["--video", "out.mp4"], Some("14")),
            "--bitrate" => (vec!["--video", "out.mp4"], Some("20M")),
            "--duration" => (vec![], Some("auto")),
            "--keys" => (vec![], Some("top-right")),
            "--keys-theme" => (vec![], Some("light")),
            "--crop" => (vec![], Some("0,0,100,100")),
            "--tree" => (vec![], Some("tree.json")),
            "--tree-at" => (vec!["--tree", "tree.json"], Some("0.1,0.5")),
            "--html" => (vec![], Some("out.html")),
            "--html-widths" => (vec![], Some("360,640")),
            "--html-template" => (vec![], Some("template.html")),
            "--trace" => (vec![], Some("trace.jsonl")),
            "--window-script" => (vec![], Some(script_str.as_str())),
            "--inspect-socket" => (vec![], Some("inspect.sock")),
            "--inspect-background" => (vec!["--inspect-socket", "inspect.sock"], None),
            "--window" => (vec![], Some("main")),
            "--cpu-boot" => (vec!["--snap", "out.png"], Some("cpu-boot")),
            _ => (vec![], None),
        }
    };

    let all = flags_for(true);

    // Forward direction: every listed flag is accepted by the parser with its advertised FlagValue.
    for spec in all {
        if spec.name == "--help" {
            assert_eq!(spec.short, Some("-h"));
            assert_eq!(spec.value, FlagValue::None);
            assert_eq!(lookup_flag("--help"), Some(FlagId::Help));
            assert_eq!(lookup_flag("-h"), Some(FlagId::Help));
            let err = Args::try_parse_from(vec_s(&["--help=foo"])).unwrap_err().message();
            assert!(err.contains("does not take a value"), "--help=foo: {err}");
            continue;
        }
        #[cfg(feature = "hot")]
        if spec.name == "--hot" {
            assert_eq!(spec.short, None);
            assert_eq!(spec.value, FlagValue::None);
            assert_eq!(spec.feature, Some("hot"));
            assert_eq!(lookup_flag("--hot"), Some(FlagId::Hot));
            let err = Args::try_parse_from(vec_s(&["--hot=1"])).unwrap_err().message();
            assert!(err.contains("does not take a value"), "--hot=1: {err}");
            continue;
        }

        let (companions, sample) = sample_for(spec.name);
        match spec.value {
            FlagValue::None => {
                assert!(sample.is_none(), "unexpected sample value for FlagValue::None flag {}", spec.name);
                let mut argv = vec_s(&companions);
                argv.push(spec.name.to_owned());
                let (_, extra) = Args::parse_process_argv(argv, true);
                assert!(extra.is_empty(), "{} left unexpected extra args: {extra:?}", spec.name);

                let mut eq_argv = vec_s(&companions);
                eq_argv.push(format!("{}=1", spec.name));
                let err = Args::try_parse_from(eq_argv).unwrap_err().message();
                assert!(err.contains("does not take a value"), "{}=1: {err}", spec.name);
            }
            FlagValue::Required(_) => {
                let value = sample.unwrap_or_else(|| panic!("add a sample value in args_tests.rs for {}", spec.name));
                let mut argv = vec_s(&companions);
                argv.push(spec.name.to_owned());
                argv.push(value.to_owned());
                let (_, extra) = Args::parse_process_argv(argv, true);
                assert!(extra.is_empty(), "{} {value} left unexpected extra args: {extra:?}", spec.name);

                let mut eq_argv = vec_s(&companions);
                eq_argv.push(format!("{}={value}", spec.name));
                let (_, eq_extra) = Args::parse_process_argv(eq_argv, true);
                assert!(eq_extra.is_empty(), "{}={value} left unexpected extra args: {eq_extra:?}", spec.name);
                if spec.repeatable {
                    let mut repeated = vec_s(&companions);
                    repeated.extend([spec.name.to_owned(), value.to_owned(), format!("{}={value}", spec.name)]);
                    let (args, extra) = Args::parse_process_argv(repeated, true);
                    assert!(extra.is_empty(), "repeated {} left unexpected extra args: {extra:?}", spec.name);
                    assert_eq!(args.crops.len(), 2, "repeated {} should accumulate", spec.name);
                }
            }
            FlagValue::Optional(_) => {
                let value = sample.unwrap_or_else(|| panic!("add a sample value in args_tests.rs for {}", spec.name));
                let mut bare = vec_s(&companions);
                bare.push(spec.name.to_owned());
                let (_, extra_bare) = Args::parse_process_argv(bare, true);
                assert!(extra_bare.is_empty(), "bare {} left unexpected extra args: {extra_bare:?}", spec.name);

                let mut bare_then_app = vec_s(&companions);
                bare_then_app.extend([spec.name.to_owned(), "--app-flag".to_owned()]);
                let (_, extra_app) = Args::parse_process_argv(bare_then_app, true);
                assert_eq!(extra_app, vec_s(&["--app-flag"]), "bare {} swallowed app flag", spec.name);

                let mut with_val = vec_s(&companions);
                with_val.extend([spec.name.to_owned(), value.to_owned()]);
                let (_, extra_val) = Args::parse_process_argv(with_val, true);
                assert!(extra_val.is_empty(), "{} {value} left unexpected extra args: {extra_val:?}", spec.name);

                let mut eq_then_pos = vec_s(&companions);
                eq_then_pos.extend([format!("{}={value}", spec.name), "keep-me".to_owned()]);
                let (_, extra_eq) = Args::parse_process_argv(eq_then_pos, true);
                assert_eq!(extra_eq, vec_s(&["keep-me"]), "{}={value} left unexpected extra args: {extra_eq:?}", spec.name);
            }
            other => panic!("unexpected FlagValue {other:?} on {}", spec.name),
        }
    }

    // Reverse direction: every parser-known flag in FLAG_NAMES is listed in flags().
    let known = flag_names();
    assert_eq!(all.len(), known.len());
    for (id, name, short) in known {
        assert_eq!(lookup_flag(name), Some(*id));
        if let Some(short) = short {
            assert_eq!(lookup_flag(short), Some(*id));
        }
        assert!(
            all.iter().any(|spec| spec.name == *name && spec.short == *short),
            "parser flag {name} ({short:?}) missing from flags()"
        );
    }
}

#[test]
fn flags_feature_gating() {
    let all = flags_for(true);
    let hot_flags = ["--hot", "--snap-on-patch", "--hot-control"];
    #[cfg(feature = "hot")]
    {
        for name in hot_flags {
            let spec = all.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} missing under feature hot"));
            assert_eq!(spec.feature, Some("hot"));
        }
        for spec in all {
            if !hot_flags.contains(&spec.name) {
                assert_eq!(spec.feature, None, "unexpected feature on {}", spec.name);
            }
        }
    }
    #[cfg(not(feature = "hot"))]
    {
        for name in hot_flags {
            assert!(!all.iter().any(|s| s.name == name), "{name} must not appear without feature hot");
        }
        for spec in all {
            assert_eq!(spec.feature, None, "unexpected feature on {}", spec.name);
        }
    }
}

#[test]
fn flags_empty_without_dev_tooling() {
    assert!(flags_for(false).is_empty());
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test))]
    assert_eq!(flags(), flags_for(true));
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test)))]
    assert!(flags().is_empty());
}

#[test]
fn font_smoothing_flag_parses_all_modes_and_rejects_unknown() {
    use super::args::parse_font_smoothing;
    use crate::FontSmoothing;

    let cases = [
        ("on", FontSmoothing::On),
        ("On", FontSmoothing::On),
        ("off", FontSmoothing::Off),
        ("OFF", FontSmoothing::Off),
        ("windfoil", FontSmoothing::Windfoil),
        ("windfoil-chromium", FontSmoothing::WindfoilChromium),
        ("WindfoilChromium", FontSmoothing::WindfoilChromium),
        ("windfoil-rgb", FontSmoothing::WindfoilRgb),
        ("WindfoilRgb", FontSmoothing::WindfoilRgb),
        ("slug", FontSmoothing::Slug),
        ("hinted-gpu", FontSmoothing::HintedGpu),
        ("HintedGpu", FontSmoothing::HintedGpu),
        ("hinted", FontSmoothing::Hinted),
        ("direct-write", FontSmoothing::DirectWrite),
        ("DirectWrite", FontSmoothing::DirectWrite),
        ("clear-type", FontSmoothing::ClearType),
        ("ClearType", FontSmoothing::ClearType),
    ];
    for (raw, expected) in cases {
        assert_eq!(parse_font_smoothing(raw), Ok(expected), "parse {raw:?}");
        let (args, _) = Args::try_parse_from(vec_s(&["--font-smoothing", raw]))
            .unwrap_or_else(|e| panic!("argv {raw:?}: {}", e.message()));
        assert_eq!(args.font_smoothing, Some(expected), "argv {raw:?}");
    }
    // Every FontSmoothing::ALL variant is reachable by its Debug name.
    for mode in FontSmoothing::ALL {
        let name = format!("{mode:?}");
        assert_eq!(parse_font_smoothing(&name), Ok(mode), "Debug name {name}");
    }
    assert!(parse_font_smoothing("unknown").is_err());
    assert!(parse_font_smoothing("").is_err());
}

#[test]
fn inspect_socket_flag_parsing_validation_and_gating() {
    let raw = vec_s(&["--inspect-socket", "/tmp/rune.sock", "--doc", "a.txt"]);
    let (off, extra_off) = Args::parse_process_argv(raw.clone(), false);
    assert!(off.inspect_socket.is_none());
    assert_eq!(extra_off, raw, "release builds without tooling ignore --inspect-socket");

    let (on, extra_on) = Args::parse_process_argv(raw, true);
    assert_eq!(on.inspect_socket, Some(PathBuf::from("/tmp/rune.sock")));
    assert!(!on.headless(), "--inspect-socket alone targets a live window");
    assert!(!on.headless_inspect_socket());
    assert_eq!(extra_on, vec_s(&["--doc", "a.txt"]));

    // Headless mode activates when --inspect-socket is paired with --realtime, --duration, or --max-duration.
    for argv in [
        &["--realtime", "--inspect-socket", "/tmp/rune.sock"][..],
        &["--realtime", "--inspect-socket", "/tmp/rune.sock", "--size", "800x600", "--scale", "2", "--theme", "dark", "--fps", "30", "--window", "main"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--duration", "5"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--max-duration", "10"][..],
        &["--realtime", "--inspect-socket", "/tmp/rune.sock", "--duration", "5", "--max-duration", "10"][..],
    ] {
        let (parsed, extra) = Args::try_parse_from(vec_s(argv)).unwrap_or_else(|e| panic!("{argv:?}: {}", e.message()));
        assert!(parsed.headless(), "expected headless for {argv:?}");
        assert!(parsed.headless_inspect_socket(), "expected headless_inspect_socket for {argv:?}");
        assert!(extra.is_empty());
    }

    // Release builds without tooling ignore headless --realtime --inspect-socket too.
    let headless_raw = vec_s(&["--realtime", "--inspect-socket", "/tmp/rune.sock"]);
    let (off_hl, extra_hl) = Args::parse_process_argv(headless_raw.clone(), false);
    assert!(!off_hl.headless() && off_hl.inspect_socket.is_none());
    assert_eq!(extra_hl, headless_raw);

    let empty = Args { inspect_socket: Some(PathBuf::from("")), ..Args::defaults() };
    assert!(empty.validate().is_err());

    // Contradictory one-shot capture, script, export, listing, and invalid duration combinations fail.
    for bad in [
        &["--inspect-socket", "/tmp/rune.sock", "--snap", "out.png"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--tree", "out.json"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--script", "s.json"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--plan", "p.json"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--video", "v.mp4"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--out", "frames"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--strip", "s.png"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--frames", "10"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--trace", "t.jsonl"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--until-idle", "1"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--clip-out", "c.json"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--first-pixels"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--html", "out.html"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--list-scenes"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--list-stories"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--list-windows"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--desktop", "bg.png"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--realtime", "--native"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--duration", "auto"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--duration", "0"][..],
        &["--inspect-socket", "/tmp/rune.sock", "--duration", "-1"][..],
    ] {
        assert!(Args::try_parse_from(vec_s(bad)).is_err(), "expected validation error for {bad:?}");
    }
    let desktop_err = Args::try_parse_from(vec_s(&["--inspect-socket", "/tmp/rune.sock", "--desktop", "bg.png"])).unwrap_err();
    let msg = desktop_err.message();
    assert!(msg.contains("--realtime --inspect-socket"), "unexpected desktop error: {msg}");
    assert!(RELAUNCH_DROPS.contains(&"--inspect-socket"));
}

#[test]
fn stage_flag_parsing_validation_and_gating() {
    use super::args::parse_stage;

    assert_eq!(parse_stage("840x900"), Ok((840.0, 900.0)));
    assert_eq!(parse_stage("400x300.5"), Ok((400.0, 300.5)));
    assert_eq!(parse_stage(" 120 x 80 "), Ok((120.0, 80.0)));
    for bad in ["0x900", "840x0", "-1x900", "NaNx900", "infx900", "840", "axb", "840x900x1", ""] {
        let err = parse_stage(bad).unwrap_err();
        assert!(err.contains("--stage is WxH, both above 0"), "{bad}: {err}");
    }

    let raw = vec_s(&["--playground", "Sheet/Pane", "--stage", "840x900", "--snap", "out.png"]);
    let (off, extra_off) = Args::parse_process_argv(raw.clone(), false);
    assert!(off.stage.is_none());
    assert!(!off.headless());
    assert_eq!(extra_off, raw, "release builds without tooling ignore --stage");

    let (bare, extra) = Args::try_parse_from(vec_s(&["--playground", "--stage", "840x900"])).unwrap();
    assert_eq!(bare.stage, Some((840.0, 900.0)));
    assert!(!bare.headless());
    assert!(extra.is_empty());

    let (snap, _) = Args::try_parse_from(vec_s(&["--playground", "Sheet/Pane", "--stage", "840x900", "--scale", "2", "--snap", "out.png"])).unwrap();
    assert_eq!(snap.stage, Some((840.0, 900.0)));
    assert!(snap.headless());

    let (reordered, _) = Args::try_parse_from(vec_s(&["--stage", "1340x1520", "--playground", "Sheet/Pane", "--stage-only", "--out", "frames"])).unwrap();
    assert_eq!(reordered.stage, Some((1340.0, 1520.0)));
    assert!(reordered.stage_only);

    let (whole, _) = Args::try_parse_from(vec_s(&["--playground", "Sheet/Pane", "--stage", "840x900", "--whole-window", "--snap", "out.png"])).unwrap();
    assert_eq!(whole.stage, Some((840.0, 900.0)));
    assert!(whole.whole_window);

    let (legacy, _) = Args::try_parse_from(vec_s(&["--playground", "Sheet/Pane", "--size", "1306x900", "--snap", "out.png"])).unwrap();
    assert_eq!(legacy.size, Some((1306.0, 900.0)));
    assert!(legacy.stage.is_none());

    let missing_val = Args::try_parse_from(vec_s(&["--playground", "--stage"])).unwrap_err().message();
    assert!(missing_val.contains("needs a value"), "{missing_val}");

    let bad_val = Args::try_parse_from(vec_s(&["--playground", "--stage", "0x900"])).unwrap_err().message();
    assert!(bad_val.contains("--stage is WxH"), "{bad_val}");

    let no_pg = Args::try_parse_from(vec_s(&["--stage", "840x900", "--snap", "out.png"])).unwrap_err().message();
    assert!(no_pg.contains("--stage needs --playground"), "{no_pg}");

    let conflict = Args::try_parse_from(vec_s(&["--playground", "--size", "1306x900", "--stage", "840x900"])).unwrap_err().message();
    assert!(conflict.contains("--stage conflicts with --size"), "{conflict}");

    assert_eq!(
        Args { stage: Some((840.0, 900.0)), ..Args::defaults() }.validate(),
        Err("--stage needs --playground"),
    );
    assert_eq!(
        Args { playground: Some(None), size: Some((1306.0, 900.0)), stage: Some((840.0, 900.0)), ..Args::defaults() }.validate(),
        Err("--stage conflicts with --size"),
    );
    for bad in [(0.0, 100.0), (100.0, 0.0), (-1.0, 100.0), (100.0, -1.0), (f32::NAN, 100.0), (100.0, f32::INFINITY)] {
        assert_eq!(
            Args { playground: Some(None), stage: Some(bad), ..Args::defaults() }.validate(),
            Err("--stage must be finite and above zero"),
            "{bad:?}",
        );
    }
}

#[test]
fn prefer_and_text_scale_flags_parse_sanitize_and_reject_invalid() {
    use super::args::{PreferPrefs, parse_prefer, parse_text_scale};

    assert!(HELP.contains("--prefer"));
    assert!(HELP.contains("--text-scale"));

    let empty = Args::defaults();
    assert_eq!(empty.prefer, PreferPrefs::default());
    assert_eq!(empty.text_scale, None);
    assert!(!empty.headless());

    let (parsed, extra) = Args::try_parse_from(vec_s(&[
        "--prefer", "reduce-motion, increase-contrast",
        "--text-scale", "1.3",
    ])).unwrap();
    assert!(extra.is_empty());
    assert!(!parsed.headless());
    assert_eq!(
        parsed.prefer,
        PreferPrefs { reduce_motion: Some(true), reduce_transparency: None, increase_contrast: Some(true) }
    );
    assert_eq!(parsed.text_scale, Some(1.3));

    assert_eq!(
        parse_prefer("reduce-motion,reduce-transparency,increase-contrast,reduce-motion").unwrap(),
        PreferPrefs { reduce_motion: Some(true), reduce_transparency: Some(true), increase_contrast: Some(true) }
    );
    for bad in ["", "   ", ",", "reduce-motion,", ",reduce-motion", "reduce-motion,,increase-contrast", "unknown", "reduce_motion"] {
        assert!(parse_prefer(bad).is_err(), "expected --prefer {bad:?} to fail");
    }
    assert!(Args::try_parse_from(vec_s(&["--prefer"])).unwrap_err().message().contains("needs a value"));
    assert!(Args::try_parse_from(vec_s(&["--text-scale"])).unwrap_err().message().contains("needs a value"));

    // Positive finite out-of-range scales clamp identically to platform::text_scale::sanitize.
    assert_eq!(parse_text_scale("0.1"), Ok(0.25));
    assert_eq!(parse_text_scale("1.3"), Ok(1.3));
    assert_eq!(parse_text_scale("10.0"), Ok(5.0));
    for bad in ["", "abc", "0", "-0.0", "-1.5", "NaN", "inf", "-inf", "1e40"] {
        assert!(parse_text_scale(bad).is_err(), "expected --text-scale {bad:?} to fail");
    }
    for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            Args { text_scale: Some(bad), ..Args::defaults() }.validate(),
            Err("--text-scale must be finite and above zero"),
            "{bad:?}",
        );
    }

    let raw = vec_s(&["--prefer", "reduce-motion", "--text-scale", "1.5", "--snap", "out.png"]);
    let (off, extra_off) = Args::parse_process_argv(raw.clone(), false);
    assert_eq!(off.prefer, PreferPrefs::default());
    assert_eq!(off.text_scale, None);
    assert_eq!(extra_off, raw);
}

#[test]
fn plan_flag_parsing_validation_and_gating() {
    assert!(HELP.contains("--plan"));

    let (file_plan, extra) = Args::try_parse_from(vec_s(&["--plan", "gallery.json"])).unwrap();
    assert!(extra.is_empty());
    assert!(file_plan.headless());
    assert_eq!(file_plan.plan, Some(PathBuf::from("gallery.json")));

    let (stdin_plan, extra) = Args::try_parse_from(vec_s(&[
        "--plan", "-", "--stage", "840x900", "--scale", "2", "--theme", "light",
        "--prefer", "reduce-motion,increase-contrast", "--text-scale", "1.25",
        "--at", "0.25", "--fps", "30", "--crop", "card", "--whole-window", "--settle",
    ])).unwrap();
    assert!(extra.is_empty());
    assert!(stdin_plan.headless());
    assert_eq!(stdin_plan.plan, Some(PathBuf::from("-")));
    assert_eq!(stdin_plan.stage, Some((840.0, 900.0)));
    assert_eq!(stdin_plan.crop_key.as_deref(), Some("card"));
    assert!(stdin_plan.whole_window);
    assert!(stdin_plan.settle);

    // Release builds without tooling leave --plan untouched in extra_args.
    let raw = vec_s(&["--plan", "gallery.json", "--app-arg"]);
    let (off, extra_off) = Args::parse_process_argv(raw.clone(), false);
    assert!(off.plan.is_none());
    assert!(!off.headless());
    assert_eq!(extra_off, raw);

    assert!(Args::try_parse_from(vec_s(&["--plan"])).unwrap_err().message().contains("needs a value"));
    assert_eq!(
        Args { plan: Some(PathBuf::from("")), ..Args::defaults() }.validate(),
        Err("--plan needs a non-empty file path or - for stdin"),
    );

    for bad in [
        &["--plan", "p.json", "--playground", "Story"][..],
        &["--plan", "p.json", "--variant", "1"][..],
        &["--plan", "p.json", "--snap", "out.png"][..],
        &["--plan", "p.json", "--out", "frames"][..],
        &["--plan", "p.json", "--video", "out.mp4"][..],
        &["--plan", "p.json", "--strip", "strip.png"][..],
        &["--plan", "p.json", "--tree", "tree.json"][..],
        &["--plan", "p.json", "--trace", "trace.jsonl"][..],
        &["--plan", "p.json", "--html", "out.html"][..],
        &["--plan", "p.json", "--desktop", "bg.png"][..],
        &["--plan", "p.json", "--script", "s.json"][..],
        &["--plan", "p.json", "--list-stories"][..],
        &["--plan", "p.json", "--list-scenes"][..],
        &["--plan", "p.json", "--list-windows"][..],
        &["--plan", "p.json", "--first-pixels"][..],
        &["--plan", "p.json", "--frames", "5"][..],
        &["--plan", "p.json", "--duration", "1"][..],
        &["--plan", "p.json", "--until-idle", "0.5"][..],
        &["--plan", "p.json", "--max-duration", "2"][..],
        &["--plan", "p.json", "--native"][..],
        &["--plan", "p.json", "--realtime"][..],
        &["--plan", "p.json", "--at", "-0.5"][..],
        &["--plan", "p.json", "--at", "mark:start"][..],
        &["--plan", "p.json", "--theme", "sepia"][..],
        &["--plan", "p.json", "--size", "800x600", "--stage", "400x300"][..],
        &["--plan", "p.json", "--inspect-socket", "rune.sock"][..],
    ] {
        assert!(Args::try_parse_from(vec_s(bad)).is_err(), "expected {bad:?} to fail validation");
    }
}

#[test]
fn video_encoding_flags_parse_validate_and_gate() {
    use super::record::{ProResProfile, VideoCodec};

    let (parsed, extra) = Args::try_parse_from(vec_s(&[
        "--video", "out.mp4", "--codec", "hevc", "--crf", "14",
    ])).unwrap();
    assert!(extra.is_empty());
    assert_eq!(parsed.video_codec, Some(VideoCodec::Hevc));
    assert_eq!(parsed.crf, Some(14));
    assert_eq!(parsed.bitrate, None);
    assert_eq!(parsed.prores, None);

    let (with_rate, _) = Args::try_parse_from(vec_s(&[
        "--video", "out.mp4", "--codec", "h264", "--bitrate", "20m",
    ])).unwrap();
    assert_eq!(with_rate.video_codec, Some(VideoCodec::H264));
    assert_eq!(with_rate.bitrate.as_deref(), Some("20M"));

    let (with_prores, _) = Args::try_parse_from(vec_s(&[
        "--video", "out.mov", "--prores", "422hq",
    ])).unwrap();
    assert_eq!(with_prores.prores, Some(ProResProfile::Hq422));

    // Release builds without tooling ignore the new flags.
    let raw = vec_s(&["--video", "out.mp4", "--codec", "hevc", "--crf", "14"]);
    let (off, extra_off) = Args::parse_process_argv(raw.clone(), false);
    assert_eq!(off.video_codec, None);
    assert_eq!(off.crf, None);
    assert_eq!(extra_off, raw);

    for bad in [
        &["--codec", "hevc"][..],
        &["--prores", "4444xq"][..],
        &["--crf", "14"][..],
        &["--bitrate", "20M"][..],
        &["--video", "out.mp4", "--crf", "14", "--bitrate", "20M"][..],
        &["--video", "out.mov", "--codec", "hevc", "--prores", "4444"][..],
        &["--video", "out.mp4", "--codec", "invalid"][..],
        &["--video", "out.mov", "--prores", "invalid"][..],
        &["--video", "out.mp4", "--crf", "-1"][..],
        &["--video", "out.mp4", "--bitrate", "10M;rm"][..],
    ] {
        assert!(Args::try_parse_from(vec_s(bad)).is_err(), "expected {bad:?} to fail");
    }
}

#[test]
fn non_tooling_release_builds_gate_overlay_vtable_and_live_tooling_hooks() {
    let erased = include_str!("../../../rune-host/src/window/spec/erased.rs").replace("\r\n", "\n");
    assert!(
        erased.contains(
            "#[cfg(not(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"json\"), test, feature = \"test-hooks\")))]\n    fn take_overlays(&mut self) -> Vec<AnyWindowSpec> { Vec::new() }"
        ),
        "Erased<S>::take_overlays must stub out without tooling so ErasedOverlay is never instantiated"
    );
    assert!(
        !erased.contains("crate::tooling") && !erased.contains("crate::desktop"),
        "window/spec/erased.rs must not reference crate::tooling or crate::desktop directly"
    );
    let erased_overlay_pos = erased.find("impl ErasedWindow for ErasedOverlay").expect("ErasedOverlay impl");
    let erased_overlay = &erased[erased_overlay_pos..];
    assert!(
        erased_overlay.contains(
            "#[cfg(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"devtools\"), test, feature = \"test-hooks\"))]\n    fn into_headless_spec(self: Box<Self>) -> crate::window::tooling_hooks::ErasedHeadlessSpec {\n        crate::window::tooling_hooks::ErasedHeadlessSpec::Overlay(self.0)\n    }"
        ),
        "ErasedOverlay::into_headless_spec must remain gated under tooling/devtools-debug builds"
    );
    let headless_spec = include_str!("../../../rune-devtools/src/tooling/headless/windows/spec.rs").replace("\r\n", "\n");
    assert!(
        headless_spec.contains(
            "fn without_tooling_error() -> crate::app::StartError {\n    crate::app::StartError::Window(crate::app::WITHOUT_TOOLING.into())\n}"
        ) && headless_spec.matches("Err(without_tooling_error())").count() >= 2,
        "headless/windows/spec.rs must return StartError::Window(WITHOUT_TOOLING) when tooling is gated out"
    );

    let host = include_str!("../../../rune-host/src/window/host.rs").replace("\r\n", "\n");
    for gated in [
        "#[cfg(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"json\"), test, feature = \"test-hooks\"))]\n#[doc(hidden)] pub mod inspect;",
        "#[cfg(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"json\"), test, feature = \"test-hooks\"))]\n#[doc(hidden)] pub mod window_script;",
        "#[cfg(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"json\"), test, feature = \"test-hooks\"))]\n    #[doc(hidden)] pub trace: Option<tooling_hooks::TraceHandle>,",
        "#[cfg(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"json\"), test, feature = \"test-hooks\"))]\n    #[doc(hidden)] pub window_script: Option<window_script::WindowScript>,",
        "#[cfg(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"json\"), test, feature = \"test-hooks\"))]\n    #[doc(hidden)] pub inspect: inspect_state::HostInspectState,",
    ] {
        assert!(host.contains(gated), "missing release gate in window/host.rs: {gated}");
    }

    let startup = include_str!("../../../rune-host/src/window/startup.rs").replace("\r\n", "\n");
    assert!(
        startup.contains(
            "#[cfg(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"json\"), test, feature = \"test-hooks\"))]\n    #[doc(hidden)] pub inspect: Option<host::inspect::InspectBridge>,"
        ),
        "Windows::inspect must be gated out of non-tooling release builds"
    );

    let event_loop = include_str!("../../../rune-host/src/window/event_loop.rs").replace("\r\n", "\n");
    assert!(
        event_loop.contains("if args.window_script.is_some() || args.trace.is_some()"),
        "run_configured must reject --window-script and --trace when compiled without tooling"
    );

    let args = include_str!("../../../rune-devtools/src/tooling/args.rs").replace("\r\n", "\n");
    assert!(
        args.contains(
            "#[cfg(any(feature = \"tooling\", feature = \"hot\", all(debug_assertions, feature = \"devtools\"), test, feature = \"test-hooks\"))]\n        if a.window_script.is_some()"
        ),
        "Args::try_parse_split must gate try_read_window_script out of non-tooling release builds"
    );
}

#[test]
fn default_features_keep_heavy_audio_and_woff2_codecs_opt_in() {
    fn default_line<'a>(manifest: &'a str, name: &str) -> &'a str {
        manifest
            .lines()
            .find(|line| line.trim_start().starts_with("default = ["))
            .unwrap_or_else(|| panic!("{name} must define default features"))
    }

    let rune = include_str!("../../Cargo.toml").replace("\r\n", "\n");
    let rune_default = default_line(&rune, "crates/rune/Cargo.toml");
    for opt_in in ["audio-decode", "ogg-audio", "woff2"] {
        assert!(
            !rune_default.contains(&format!("\"{opt_in}\"")),
            "crates/rune/Cargo.toml default must keep `{opt_in}` opt-in: {rune_default}"
        );
    }
    assert!(rune.contains("native-surface = [\"full-runtime\", \"dep:rune-media-surface\", \"rune-render-core/media\", \"rune-render-fx?/media\", \"rune-el/media\", \"rune-runtime/media\", \"rune-runtime-paint/media\", \"rune-host/native-surface\", \"rune-devtools?/native-surface\"]"));
    assert!(rune.contains("media = [\"native-surface\", \"dep:rune-media-av\", \"rune-host/media\", \"rune-devtools?/media\"]"));
    assert!(rune.contains("audio-decode = [\"media\", \"rune-media-av?/audio-decode\"]"));
    assert!(rune.contains("ogg-audio = [\"macos-media\", \"windows-media\", \"rune-media-av?/ogg-audio\"]"));
    assert!(rune.contains("woff2 = [\"text-full\", \"rune-text/woff2\"]"));

    let media = include_str!("../../../rune-media-av/Cargo.toml").replace("\r\n", "\n");
    let media_default = default_line(&media, "crates/rune-media-av/Cargo.toml");
    for opt_in in ["audio-decode", "ogg-audio"] {
        assert!(
            !media_default.contains(&format!("\"{opt_in}\"")),
            "crates/rune-media-av/Cargo.toml default must keep `{opt_in}` opt-in: {media_default}"
        );
    }

    let text = include_str!("../../../rune-text/Cargo.toml").replace("\r\n", "\n");
    let text_default = default_line(&text, "crates/rune-text/Cargo.toml");
    assert!(
        !text_default.contains("\"woff2\""),
        "crates/rune-text/Cargo.toml default must keep `woff2` opt-in on native targets: {text_default}"
    );
    assert!(text.contains("woff2 = [\"text-full\", \"rune-text-fonts/woff2\"]"));
    let text_fonts = include_str!("../../../rune-text-fonts/Cargo.toml").replace("\r\n", "\n");
    assert!(
        !default_line(&text_fonts, "crates/rune-text-fonts/Cargo.toml").contains("\"woff2\"")
            && text_fonts.contains("woff2 = [\"dep:rune-brotli\"]")
            && text_fonts.contains("rune-brotli = { workspace = true, default-features = false, optional = true }"),
        "crates/rune-text-fonts/Cargo.toml must keep woff2 and rune-brotli optional on non-browser targets"
    );
}

#[test]
fn set_extra_args_populates_slot_and_first_call_wins() {
    use std::sync::OnceLock;

    use crate::app::{extra_args_in, set_extra_args_in};

    let slot = OnceLock::new();
    assert!(extra_args_in(&slot).is_empty());

    let initial = vec_s(&["--server", "http://127.0.0.1:4096", "--theme", "dark", "--help"]);
    set_extra_args_in(&slot, initial.clone());
    assert_eq!(extra_args_in(&slot), initial.as_slice());

    set_extra_args_in(&slot, vec_s(&["--ignored"]));
    assert_eq!(extra_args_in(&slot), initial.as_slice());

    let empty_slot = OnceLock::new();
    set_extra_args_in(&empty_slot, Vec::new());
    set_extra_args_in(&empty_slot, vec_s(&["--late"]));
    assert!(extra_args_in(&empty_slot).is_empty());
}

#[test]
fn set_extra_args_public_signature_and_scoped_guard() {
    use crate::app::ExtraArgsGuard;

    // Compile-time checks against the public API without mutating process-wide EXTRA.
    let _: fn(Vec<String>) = crate::tooling::set_extra_args;
    let _: fn() -> &'static [String] = crate::tooling::extra_args;
    let _: fn() -> &'static [String] = crate::extra_args;

    {
        let _outer = ExtraArgsGuard::push(vec_s(&["--server", "http://127.0.0.1:4096"]));
        assert_eq!(crate::extra_args(), ["--server", "http://127.0.0.1:4096"].as_slice());
        {
            let _inner = ExtraArgsGuard::push(vec_s(&["--session", "abc"]));
            assert_eq!(crate::extra_args(), ["--session", "abc"].as_slice());
        }
        assert_eq!(crate::extra_args(), ["--server", "http://127.0.0.1:4096"].as_slice());
    }
}

#[test]
fn native_cli_parsing_remains_invariant_with_tooling() {
    use super::StartError;

    let (parsed, extra) = Args::try_parse_from(vec_s(&[
        "--size", "1024x768",
        "--scale", "2",
        "--theme", "dark",
        "--snap", "out.png",
        "--server", "http://127.0.0.1:4096",
        "--custom-flag",
    ]))
    .expect("native CLI flags must continue to parse");
    assert!(parsed.headless());
    assert_eq!(parsed.size, Some((1024.0, 768.0)));
    assert_eq!(parsed.scale, Some(2.0));
    assert_eq!(parsed.theme.as_deref(), Some("dark"));
    assert_eq!(parsed.snap, Some(PathBuf::from("out.png")));
    assert_eq!(extra, vec_s(&["--server", "http://127.0.0.1:4096", "--custom-flag"]));

    assert!(matches!(Args::try_parse_from(vec_s(&["--help"])), Err(StartError::Help)));
    assert!(matches!(Args::try_parse_from(vec_s(&["-h"])), Err(StartError::Help)));
    assert!(Args::try_parse_from(vec_s(&["--scale", "0"])).is_err());
    assert!(Args::try_parse_from(vec_s(&["--snap"])).is_err());
    assert!(!flags_for(true).is_empty());
    assert!(HELP.contains("--snap"));
}

#[test]
fn equals_form_flags_parse_values_and_reject_switches() {
    use crate::input::keycaps::Corner;

    let (parsed, extra) = Args::try_parse_from(vec_s(&[
        "--snap=dir/a=b.png",
        "--at=0.5",
        "--size=640x480",
        "--scale=2",
        "--theme=light",
        "--playground=Sheet/Pane",
        "--keys=top-right",
        "--crop=0,0,100,100",
        "--app-flag=123",
        "--=keep",
        "-h=keep",
    ]))
    .expect("equals-form flags must parse");
    assert!(parsed.headless());
    assert_eq!(parsed.snap, Some(PathBuf::from("dir/a=b.png")));
    assert_eq!(parsed.at, Some(0.5));
    assert_eq!(parsed.size, Some((640.0, 480.0)));
    assert_eq!(parsed.scale, Some(2.0));
    assert_eq!(parsed.theme.as_deref(), Some("light"));
    assert_eq!(parsed.playground, Some(Some("Sheet/Pane".into())));
    assert_eq!(parsed.keys, Some(Corner::TopRight));
    assert_eq!(parsed.crops, vec![[0.0, 0.0, 100.0, 100.0]]);
    assert_eq!(extra, vec_s(&["--app-flag=123", "--=keep", "-h=keep"]));

    let (stories, extra_stories) = Args::try_parse_from(vec_s(&["--list-stories=stories.json", "after"])).unwrap();
    assert_eq!(stories.list_stories, Some(Some(PathBuf::from("stories.json"))));
    assert_eq!(extra_stories, vec_s(&["after"]));

    assert!(Args::try_parse_from(vec_s(&["--keys=bogus"])).is_err());
    assert!(Args::try_parse_from(vec_s(&["--keys="])).is_err());
    assert!(Args::try_parse_from(vec_s(&["--at=bad"])).is_err());
    assert!(Args::try_parse_from(vec_s(&["--snap=out.png", "--settle=true"])).unwrap_err().message().contains("does not take a value"));
    assert!(Args::try_parse_from(vec_s(&["--help=foo"])).unwrap_err().message().contains("does not take a value"));

    #[cfg(not(feature = "hot"))]
    for bad_hot in ["--hot=1", "--snap-on-patch=out.png", "--hot-control=ctrl.json"] {
        let err = Args::try_parse_from(vec_s(&[bad_hot])).unwrap_err().message();
        assert!(err.contains("rune/hot"), "{bad_hot}: {err}");
    }

    let raw = vec_s(&["--snap=out.png", "--at=0.5"]);
    let (off, off_extra) = Args::parse_process_argv(raw.clone(), false);
    assert!(!off.headless() && off.snap.is_none() && off.at.is_none());
    assert_eq!(off_extra, raw);
}

#[test]
fn wasm32_without_tooling_strips_cli_flag_table_help_and_parser() {
    let flags_src = include_str!("../../../rune-host/src/app/flags.rs").replace("\r\n", "\n");
    for gated in [
        "#[cfg(not(all(target_arch = \"wasm32\", not(feature = \"tooling\"))))]\nmacro_rules! define_flags",
        "#[cfg(not(all(target_arch = \"wasm32\", not(feature = \"tooling\"))))]\ndefine_flags! {",
        "#[cfg(not(all(target_arch = \"wasm32\", not(feature = \"tooling\"))))]\n#[doc(hidden)] pub fn help_text() -> String",
        "#[cfg(all(target_arch = \"wasm32\", not(feature = \"tooling\")))]\n    {\n        &[]\n    }",
    ] {
        assert!(flags_src.contains(gated), "missing wasm32 CLI gate in tooling/flags.rs: {gated}");
    }

    let args_src = include_str!("../../../rune-devtools/src/tooling/args.rs").replace("\r\n", "\n");
    for gated in [
        "#[cfg(all(target_arch = \"wasm32\", not(feature = \"tooling\")))]\n        {\n            set_extra_args(argv);\n            Args::defaults()\n        }",
        "#[cfg(all(target_arch = \"wasm32\", not(feature = \"tooling\")))]\n        {\n            Ok((Args::defaults(), argv))\n        }",
        "#[cfg(not(all(target_arch = \"wasm32\", not(feature = \"tooling\"))))]\n    fn try_parse_split(",
        "#[cfg(not(all(target_arch = \"wasm32\", not(feature = \"tooling\"))))]\n#[doc(hidden)] pub static HELP:",
        "#[cfg(not(all(target_arch = \"wasm32\", not(feature = \"tooling\"))))]\n#[doc(hidden)] pub fn unwrap_parsed",
    ] {
        assert!(args_src.contains(gated), "missing wasm32 CLI gate in tooling/args.rs: {gated}");
    }

    let tooling_src = include_str!("../../../rune-devtools/src/tooling.rs").replace("\r\n", "\n");
    for gated in [
        "extra_args,",
        "set_extra_args,",
        "#[cfg(not(all(target_arch = \"wasm32\", not(feature = \"tooling\"))))]\n        help_text: || args::HELP.as_str(),",
    ] {
        assert!(tooling_src.contains(gated), "missing wasm32 CLI gate in tooling.rs: {gated}");
    }

    let start_src = include_str!("../../../rune-host/src/app/start.rs").replace("\r\n", "\n");
    for gated in [
        "#[cfg(feature = \"tooling\")]\n        Err(StartError::Help) => eprintln!(\"{}\", tooling_hooks::help_text()),",
        "#[cfg(not(all(target_arch = \"wasm32\", not(feature = \"tooling\"))))]\n            eprintln!(\"{}\", tooling_hooks::help_text());",
    ] {
        assert!(start_src.contains(gated), "missing wasm32 CLI gate in app/start.rs: {gated}");
    }
}
