use std::path::Path;

use crate::bundle::dmg::{
    DmgConfig, DmgFormat, FileDmgConfig, build_dmg_codesign_command, build_hdiutil_convert_command,
    build_hdiutil_create_command, build_tiffutil_hidpi_command, hidpi_sibling_path,
    render_finder_applescript,
};
use crate::config::parse_toml;

#[test]
fn parses_and_merges_bundle_dmg_table() {
    let base_doc = parse_toml(
        r#"
[bundle.dmg]
format = "ulmo"
applications_link = true
background = "assets/bg.png"
background_hidpi = "assets/bg@2x.png"
volume_icon = "assets/vol.icns"
window_size = [660, 420]
icon_size = 112
app_position = [170, 210]
applications_position = [490, 210]
"#,
        Path::new("Cargo.toml"),
    )
    .expect("parse base toml");
    let base_bundle = base_doc.get_key("bundle").expect("bundle table");
    let mut cfg =
        FileDmgConfig::parse(base_bundle, Path::new("Cargo.toml"), Path::new("app")).expect("dmg");

    let overlay_doc = parse_toml(
        r#"
[bundle.dmg]
icon_size = 96
"#,
        Path::new("rune.toml"),
    )
    .expect("parse overlay toml");
    let ov = FileDmgConfig::parse(
        overlay_doc.get_key("bundle").expect("bundle"),
        Path::new("rune.toml"),
        Path::new("app"),
    )
    .expect("overlay dmg");
    cfg.apply_overlay(ov);

    let resolved = cfg.resolve();
    assert_eq!(resolved.format, DmgFormat::Ulmo);
    assert!(resolved.applications_link);
    assert_eq!(resolved.background, Some(Path::new("app").join("assets/bg.png")));
    assert_eq!(resolved.background_hidpi, Some(Path::new("app").join("assets/bg@2x.png")));
    assert_eq!(resolved.volume_icon, Some(Path::new("app").join("assets/vol.icns")));
    assert_eq!(resolved.window_size, Some((660, 420)));
    assert_eq!(resolved.icon_size, Some(96));
    assert_eq!(resolved.app_position, Some((170, 210)));
    assert_eq!(resolved.applications_position, Some((490, 210)));
    assert!(resolved.needs_rw_mount());
    assert!(resolved.needs_finder_script());
}

#[test]
fn rejects_invalid_dmg_config_keys_and_values() {
    for snippet in [
        "[bundle.dmg]\nformat = \"UDBZ\"\n",
        "[bundle.dmg]\nwindow_size = [0, 400]\n",
        "[bundle.dmg]\nicon_size = 8\n",
        "[bundle.dmg]\napp_position = [10]\n",
        "[bundle.dmg]\nunknown_key = true\n",
    ] {
        let doc = parse_toml(snippet, Path::new("rune.toml")).expect("valid toml");
        let res = FileDmgConfig::parse(
            doc.get_key("bundle").expect("bundle"),
            Path::new("rune.toml"),
            Path::new("."),
        );
        assert!(res.is_err(), "expected error for {snippet:?}");
    }
}

#[test]
fn builds_dmg_commands_hidpi_sibling_and_escaped_applescript() {
    let create = build_hdiutil_create_command(
        Path::new("stage"),
        "Demo",
        DmgFormat::Ulmo.as_str(),
        Path::new("Demo.dmg"),
    );
    assert_eq!(create.program, "hdiutil");
    assert!(create.args.iter().any(|a| a == "ULMO"));

    let conv = build_hdiutil_convert_command(Path::new("rw.dmg"), DmgFormat::Ulmo, Path::new("out.dmg"));
    assert_eq!(conv.program, "hdiutil");
    assert!(conv.args.iter().any(|a| a == "convert"));
    assert!(conv.args.iter().any(|a| a == "ULMO"));

    let tiff = build_tiffutil_hidpi_command(
        Path::new("bg.png"),
        Path::new("bg@2x.png"),
        Path::new("bg.tiff"),
    );
    assert_eq!(tiff.program, "tiffutil");
    assert_eq!(tiff.args[0], "-cathidpicheck");

    let sign = build_dmg_codesign_command(Path::new("Demo.dmg"), "Developer ID Application: Example");
    assert_eq!(sign.program, "codesign");
    assert!(!sign.args.iter().any(|a| a == "--deep"));
    assert!(sign.args.iter().any(|a| a == "--timestamp"));

    assert_eq!(
        hidpi_sibling_path(Path::new("assets/bg.png")),
        Some(Path::new("assets/bg@2x.png").to_path_buf())
    );
    assert_eq!(hidpi_sibling_path(Path::new("assets/bg@2x.png")), None);

    let dmg = DmgConfig {
        window_size: Some((640, 400)),
        icon_size: Some(100),
        app_position: Some((150, 190)),
        applications_position: Some((480, 190)),
        ..DmgConfig::default()
    };
    let script = render_finder_applescript("My \"App\"", "My \"App\".app", &dmg, Some("background.tiff"));
    assert!(script.contains("tell disk \"My \\\"App\\\"\""));
    assert!(script.contains("file \".background:background.tiff\""));
    assert!(script.contains("{200, 120, 840, 520}"));
    assert!(script.contains("item \"Applications\""));
}
