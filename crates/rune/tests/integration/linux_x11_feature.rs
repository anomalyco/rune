#[test]
fn x11_feature_is_default_on_and_opt_out_drops_rune_window_x11_and_rune_core_x11() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let transfer_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-transfer/Cargo.toml"
    ))
    .expect("read crates/rune-transfer/Cargo.toml");
    let window_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-window/Cargo.toml"
    ))
    .expect("read crates/rune-window/Cargo.toml");

    assert!(
        rune_manifest.contains(r#"x11 = ["dep:rune-x11", "rune-window/x11", "rune-transfer?/x11", "rune-host?/x11", "rune-shell?/x11"]"#),
        "rune must define x11 feature enabling dep:rune-x11, rune-window/x11, and weak rune-transfer?/x11, rune-host?/x11, rune-shell?/x11"
    );

    let default_line = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("default = ["))
        .expect("crates/rune/Cargo.toml must define default features");
    assert!(
        default_line.contains(r#""x11""#),
        "x11 must be enabled by default so default Linux builds keep X11 support"
    );

    let linux_rune_section = rune_manifest
        .split(
            r#"[target.'cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))'.dependencies]"#,
        )
        .nth(1)
        .expect("crates/rune/Cargo.toml must declare Linux/BSD target dependencies");
    let linux_rw_line = linux_rune_section
        .lines()
        .take_while(|line| !line.trim_start().starts_with('['))
        .find(|line| line.trim_start().starts_with("rune-window = {"))
        .expect("crates/rune/Cargo.toml must declare Linux rune-window dependency");
    assert!(
        !linux_rw_line.contains(r#""x11""#),
        "base Linux rune-window dependency must not hardcode x11 so default-features = false can omit X11"
    );

    assert!(
        !rune_manifest.contains("x11rb")
            && !transfer_manifest.contains("x11rb")
            && !window_manifest.contains("x11rb"),
        "workspace must use first-party rune-x11 without x11rb"
    );
    assert!(
        transfer_manifest.contains(r#"x11 = ["dep:rune-x11"]"#),
        "rune-transfer must define x11 feature enabling only dep:rune-x11 without arboard"
    );
    assert!(
        !transfer_manifest.contains("arboard")
            && !transfer_manifest.contains("wl-clipboard-rs"),
        "rune-transfer must use its first-party Wayland data-control and X11 libxcb backends without arboard or wl-clipboard-rs"
    );
}