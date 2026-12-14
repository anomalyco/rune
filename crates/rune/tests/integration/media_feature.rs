//! Compile and manifest guards for Rune's default-on `media` feature:
//! - Default builds keep `rune-media`, `NativeSurface`, `Player`, `El::native_surface`, and
//!   `El::video` enabled with zero breaking changes.
//! - Opting out via `default-features = false` omits `rune-media` from both `rune` and
//!   `rune-render` (including when `metal-backend` is enabled), while preserving `SurfaceFit`,
//!   `SurfacePlace`, `ColorInfo`, `capture_color_info`, `El::pixels_fit`, `El::surface_anchor`,
//!   `El::surface_unscaled`, and the `El`/`Tx` size contracts.

use rune::image::{Matrix, Transfer};
use rune::{Align, ColorGamut, ColorInfo, Pixels, SurfaceFit, SurfacePlace, Tx, capture_color_info, el};

#[test]
fn media_feature_is_default_on_and_opt_out_drops_rune_media() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let render_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-render/Cargo.toml"
    ))
    .expect("read crates/rune-render/Cargo.toml");

    assert!(
        rune_manifest.contains(r#"media = ["dep:rune-media", "rune-render/media"]"#),
        "rune must define media feature enabling dep:rune-media and rune-render/media"
    );

    let rune_default = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("default = ["))
        .expect("crates/rune/Cargo.toml must define default features");
    assert!(
        rune_default.contains(r#""media""#),
        "media must stay enabled by default in crates/rune/Cargo.toml: {rune_default}"
    );
    assert!(
        !rune_default.contains(r#""rune-media/default""#),
        "crates/rune/Cargo.toml default must use weak rune-media?/default once rune-media is optional"
    );

    let rune_media_dep = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("rune-media = {"))
        .expect("crates/rune/Cargo.toml must declare rune-media dependency");
    assert!(
        rune_media_dep.contains("optional = true"),
        "rune-media must be optional in crates/rune/Cargo.toml: {rune_media_dep}"
    );

    let rune_metal = rune_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("metal-backend = ["))
        .expect("crates/rune/Cargo.toml must define metal-backend feature");
    assert!(
        rune_metal.contains(r#""rune-media?/metal-backend""#)
            && !rune_metal.contains(r#""rune-media/metal-backend""#),
        "rune metal-backend must use weak rune-media?/metal-backend so --no-default-features --features metal-backend does not link rune-media: {rune_metal}"
    );

    assert!(
        rune_manifest.contains(r#"macos-media = ["media", "rune-media?/macos-media"]"#),
        "macos-media must imply media and use weak rune-media?/macos-media"
    );
    assert!(
        rune_manifest.contains(r#"web-video = ["media", "rune-media?/web-video"]"#),
        "web-video must imply media and use weak rune-media?/web-video"
    );
    assert!(
        rune_manifest.contains(r#"windows-media = ["media", "rune-media?/windows-media"]"#),
        "windows-media must imply media and use weak rune-media?/windows-media"
    );
    assert!(
        rune_default.contains(r#""windows-media""#),
        "windows-media must stay enabled by default in crates/rune/Cargo.toml: {rune_default}"
    );

    assert!(
        render_manifest.contains(r#"media = ["dep:rune-media"]"#),
        "rune-render must define media feature enabling dep:rune-media"
    );
    let render_default = render_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("default = ["))
        .expect("crates/rune-render/Cargo.toml must define default features");
    assert!(
        render_default.contains(r#""media""#),
        "media must stay enabled by default in crates/rune-render/Cargo.toml: {render_default}"
    );
    let render_media_dep = render_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("rune-media = {"))
        .expect("crates/rune-render/Cargo.toml must declare rune-media dependency");
    assert!(
        render_media_dep.contains("optional = true"),
        "rune-media must be optional in crates/rune-render/Cargo.toml: {render_media_dep}"
    );
    let render_metal = render_manifest
        .lines()
        .find(|line| line.trim_start().starts_with("metal-backend = ["))
        .expect("crates/rune-render/Cargo.toml must define metal-backend feature");
    assert!(
        render_metal.contains(r#""rune-media?/metal-backend""#)
            && !render_metal.contains(r#""rune-media/metal-backend""#),
        "rune-render metal-backend must use weak rune-media?/metal-backend: {render_metal}"
    );
}

#[test]
fn non_media_surface_fit_color_info_and_size_invariants_hold() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<rune::El>(), 160, "El must remain 160 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );

    let px = Pixels::new();
    let _styled = el()
        .size(64.0, 48.0)
        .pixels_fit(&px, SurfaceFit::Fill)
        .surface_anchor(Align::Start, Align::End)
        .surface_unscaled(true);

    let place = SurfacePlace::anchored(Align::Start, Align::Center);
    assert!(SurfaceFit::Fit.placement(place, [64.0, 48.0], (32, 16)).is_some());

    let info = capture_color_info(rune::wgpu::TextureFormat::Rgba8Unorm, true);
    assert_eq!(
        info,
        ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::Srgb,
        }
    );

    #[cfg(feature = "media")]
    {
        let surf = rune::NativeSurface::new();
        let _video_el = el().size(64.0, 48.0).native_surface(&surf, SurfaceFit::Fit);
    }
}
