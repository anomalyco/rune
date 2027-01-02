use std::path::PathBuf;

use super::{Args, ArgsParseExt as _, parse_size};

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|x| (*x).to_owned()).collect()
}

#[test]
fn double_dash_forwards_trailing_tooling_flag_names_to_extra_args() {
    let (args, extra) = Args::try_parse_split(s(&["--size", "800x600", "--", "--out", "result.json", "--snap", "x.png"]))
        .expect("parse with --");
    assert!(!args.headless());
    assert_eq!(args.out, None);
    assert_eq!(args.snap, None);
    assert_eq!(args.size, Some(parse_size("800x600").expect("valid size")));
    assert_eq!(extra, s(&["--out", "result.json", "--snap", "x.png"]));
}

#[test]
fn rune_prefixed_tooling_flags_match_unprefixed_flags() {
    let (args, extra) = Args::try_parse_split(s(&["--rune-out", "frames", "--rune-size=640x480", "--app-flag"]))
        .expect("parse --rune-* flags");
    assert!(args.headless());
    assert_eq!(args.out, Some(PathBuf::from("frames")));
    assert_eq!(args.size, Some(parse_size("640x480").expect("valid size")));
    assert_eq!(extra, s(&["--app-flag"]));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unprefixed_headless_trigger_reports_only_unprefixed_flags_before_double_dash() {
    let argv = s(&["--out", "result.json"]);
    let (args, _) = Args::try_parse_split(argv.clone()).expect("parse --out");
    assert_eq!(super::unprefixed_headless_trigger(&argv, &args), Some("--out"));

    let prefixed = s(&["--rune-out", "frames", "--", "--out", "result.json"]);
    let (pargs, _) = Args::try_parse_split(prefixed.clone()).expect("parse --rune-out");
    assert_eq!(super::unprefixed_headless_trigger(&prefixed, &pargs), None);
}

#[test]
fn required_value_flags_reject_following_flags_and_separator() {
    use crate::app::flags::{FlagValue, flags_for};

    for (argv, expected) in [
        (&["--tree", "--scene", "on"][..], "--tree needs a value"),
        (&["--tree", "--scene=on"][..], "--tree needs a value"),
        (&["--tree", "--rune-scene", "on"][..], "--tree needs a value"),
        (&["--rune-tree", "--scene", "on"][..], "--rune-tree needs a value"),
        (&["--tree", "--", "--app-flag"][..], "--tree needs a value"),
        (&["--tree", "--app-flag"][..], "--tree needs a value"),
        (&["--tree", "-h"][..], "--tree needs a value"),
        (&["--tree"][..], "--tree needs a value"),
        (&["--snap", "--tree", "out.json"][..], "--snap needs a value"),
        (&["--script", "--tree", "out.json"][..], "--script needs a value"),
        (&["--scene", "--tree", "out.json"][..], "--scene needs a value"),
    ] {
        let Err(err) = Args::try_parse_split(s(argv)) else {
            panic!("expected error for {argv:?}");
        };
        assert_eq!(err.message(), expected, "argv={argv:?}");
    }

    for spec in flags_for(true) {
        if !matches!(spec.value, FlagValue::Required(_)) {
            continue;
        }
        let expected = format!("{} needs a value", spec.name);
        let Err(trailing) = Args::try_parse_split(s(&[spec.name])) else {
            panic!("expected error for trailing {}", spec.name);
        };
        assert_eq!(trailing.message(), expected);
        for next in ["--", "--scene", "--rune-scene", "--app-flag", "-h"] {
            let Err(err) = Args::try_parse_split(s(&[spec.name, next])) else {
                panic!("expected error for {} {next}", spec.name);
            };
            assert_eq!(err.message(), expected, "{} {next}", spec.name);
        }
    }
}

#[test]
fn required_value_flags_keep_inline_dash_and_negative_values() {
    let (inline, extra) = Args::try_parse_split(s(&[
        "--tree=--scene",
        "--scene",
        "on",
        "--snap=--",
        "--window=-h",
        "--",
        "--app-flag",
    ]))
    .expect("inline flag-shaped values");
    assert_eq!(inline.tree, Some(PathBuf::from("--scene")));
    assert_eq!(inline.scene.as_deref(), Some("on"));
    assert_eq!(inline.snap, Some(PathBuf::from("--")));
    assert_eq!(inline.window.as_deref(), Some("-h"));
    assert_eq!(extra, s(&["--app-flag"]));

    let (stdin_plan, _) = Args::try_parse_split(s(&["--plan", "-"])).expect("--plan -");
    assert_eq!(stdin_plan.plan, Some(PathBuf::from("-")));

    let (neg_crop, _) =
        Args::try_parse_split(s(&["--snap", "out.png", "--crop", "-10,-20,100,50"]))
            .expect("negative --crop coordinates");
    assert_eq!(neg_crop.crops, vec![[-10.0, -20.0, 100.0, 50.0]]);

    let Err(neg_at) = Args::try_parse_split(s(&["--at", "-0.5"])) else {
        panic!("expected --at -0.5 to fail range validation");
    };
    assert_eq!(neg_at.message(), "--at must be finite and non-negative");
}
