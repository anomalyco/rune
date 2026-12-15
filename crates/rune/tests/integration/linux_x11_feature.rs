#[test]
fn x11_feature_is_default_on_and_opt_out_drops_rune_window_x11_x11rb_and_linux_arboard() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let transfer_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-transfer/Cargo.toml"
    ))
    .expect("read crates/rune-transfer/Cargo.toml");

    assert!(
        rune_manifest.contains(r#"x11 = ["rune-window/x11", "dep:x11rb", "rune-transfer/x11"]"#),
        "rune must define x11 feature enabling rune-window/x11, dep:x11rb, and rune-transfer/x11"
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

    let x11rb_line = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("x11rb = {"))
        .expect("crates/rune/Cargo.toml must declare x11rb dependency");
    assert!(
        x11rb_line.contains("optional = true"),
        "x11rb must be optional so Wayland-only builds omit it"
    );

    assert!(
        transfer_manifest.contains(r#"x11 = ["dep:x11rb", "dep:arboard"]"#),
        "rune-transfer must define x11 feature enabling dep:x11rb and dep:arboard"
    );
    let linux_section = transfer_manifest
        .split(
            r#"[target.'cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))'.dependencies]"#,
        )
        .nth(1)
        .expect("crates/rune-transfer/Cargo.toml must declare Linux/BSD target dependencies");
    let linux_arboard_line = linux_section
        .lines()
        .take_while(|line| !line.trim_start().starts_with('['))
        .find(|line| line.trim_start().starts_with("arboard = {"))
        .expect("crates/rune-transfer/Cargo.toml must declare Linux arboard dependency");
    assert!(
        linux_arboard_line.contains("optional = true"),
        "Linux arboard must be optional so Wayland-only builds omit X11 dependencies"
    );
    assert!(
        !linux_arboard_line.contains("wayland-data-control")
            && !transfer_manifest.contains("wl-clipboard-rs"),
        "rune-transfer must route Wayland clipboard through its in-process data-control client without wl-clipboard-rs"
    );
}