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
