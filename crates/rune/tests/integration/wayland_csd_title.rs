#[test]
fn wayland_csd_features_stay_default_on_compat_noops_without_sctk_adwaita() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");

    assert!(
        rune_manifest.contains("wayland-csd-frame = []"),
        "rune must keep wayland-csd-frame as a no-op compatibility feature without sctk-adwaita"
    );
    assert!(
        rune_manifest.contains(r#"wayland-csd-title = ["wayland-csd-frame"]"#),
        "rune must keep wayland-csd-title as a no-op compatibility feature implying wayland-csd-frame"
    );
    assert!(
        !rune_manifest.contains("wayland-csd-adwaita"),
        "crates/rune/Cargo.toml must not enable winit's sctk-adwaita features"
    );

    let default_line = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("default = ["))
        .expect("crates/rune/Cargo.toml must define default features");
    assert!(
        default_line.contains(r#""wayland-csd-frame""#),
        "wayland-csd-frame must remain enabled by default for feature compatibility"
    );
    assert!(
        default_line.contains(r#""wayland-csd-title""#),
        "wayland-csd-title must remain enabled by default for feature compatibility"
    );

    let root_manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml"))
            .expect("read workspace root Cargo.toml");
    assert!(
        !root_manifest.contains("sctk-adwaita"),
        "workspace root Cargo.toml must no longer patch or exclude vendored sctk-adwaita"
    );
    assert!(
        !std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../vendor/sctk-adwaita"
        ))
        .exists(),
        "vendor/sctk-adwaita must be retired"
    );
    assert!(
        !std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../vendor/sctk-adwaita.patch"
        ))
        .exists(),
        "vendor/sctk-adwaita.patch must be retired"
    );
}

#[test]
fn gpu_system_headerbar_renders_title_buttons_and_edges_without_sctk_adwaita() {
    let linux_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-host/src/window/titlebar/linux.rs"
    ))
    .expect("read crates/rune-host/src/window/titlebar/linux.rs");
    let rune_el_linux_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-el/src/runtime_pods/titlebar/linux.rs"
    ))
    .expect("read crates/rune-el/src/runtime_pods/titlebar/linux.rs");
    let corners_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-host/src/window/surface/corners.rs"
    ))
    .expect("read crates/rune-host/src/window/surface/corners.rs");

    assert!(
        rune_el_linux_rs.contains("pub const SYSTEM_HEADERBAR_HEIGHT: f32 = 36.0"),
        "rune-el Linux GPU CSD fallback must define the 36 pt system headerbar height"
    );
    assert!(
        rune_el_linux_rs.contains("pub fn system_csd_corner_radius("),
        "rune-el Linux GPU CSD fallback must define Rune's own floating corner radius"
    );

    let linux_compact: String = linux_rs
        .lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect();
    let reexports = |symbol: &str| {
        linux_compact.split(';').any(|stmt| {
            let Some((_, rest)) = stmt
                .split_once("pubuserune_el::runtime_pods::titlebar::linux::")
                .or_else(|| stmt.split_once("pubuserune_el::runtime_pods::titlebar::linux::"))
            else {
                return false;
            };
            rest.strip_prefix('{')
                .and_then(|inner| inner.strip_suffix('}'))
                .unwrap_or(rest)
                .split(',')
                .any(|item| item == symbol)
        })
    };

    assert!(
        reexports("SYSTEM_HEADERBAR_HEIGHT"),
        "crates/rune-host/src/window/titlebar/linux.rs must re-export SYSTEM_HEADERBAR_HEIGHT from rune_el"
    );
    assert!(
        reexports("system_csd_corner_radius"),
        "crates/rune-host/src/window/titlebar/linux.rs must re-export system_csd_corner_radius from rune_el"
    );
    assert!(
        !corners_rs.contains("WindowExtWayland::content_corner_radius"),
        "window/surface/corners.rs must compute Rune's own Linux frame corner radius instead of querying winit/sctk-adwaita"
    );
}
