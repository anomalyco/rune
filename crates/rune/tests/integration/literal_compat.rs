//! Portable exhaustive struct-literal compile guards for the public `rune` types listed in
//! `AGENTS.md`. Adding any `pub` or `pub(crate)` field, renaming/changing a field, or adding
//! `#[non_exhaustive]` must fail compilation here rather than first in a downstream app.
//!
//! Companion guards live in:
//! - `app_spec_compat.rs` (`AppSpec`)
//! - `env_compat.rs` (`Env`)
//! - `window_panel_compat.rs` (`AppSpec`, `WindowSpec`, plus `WindowOptions` / `OverlaySpec` builders)
//! - `crates/rune-kit/tests/integration/palette_seed_compat.rs` (`PaletteSeed`)
//!
//! `rune_kit::Elevation` is no longer literal-constructible (`pub(crate) input`); its
//! `Elevation::default()` + field-assignment + `with_input` contract is guarded in
//! `crates/rune-kit/tests/integration/elevation_compat.rs`.

#[cfg(feature = "media")]
use rune::native_surface::{ByteFrame, ColorInfo, Format, ImageFilter, NativeSurface, SurfaceDraw, SurfaceFit, SurfacePlace};
use rune::render::{Blend, ClipCurve, LayerSpec};
use rune::{Color, CpuFirst, Family, OpticalSize, RunOptions, ScrollSpec, Span, TextStyle};

const RUN_OPTIONS: RunOptions = RunOptions { accessory: true, cpu_first: CpuFirst::Only };

const SCROLL_SPEC: ScrollSpec = ScrollSpec { stick_bottom: true };

// Exactly TextStyle's public fields. Deliberately exhaustive: alignment is an element builder,
// not a style field. Consumers build styles with `TextStyle::new` and `..` (checked for `italic`).
const TEXT_STYLE: TextStyle = TextStyle {
    size: 13.0,
    weight: 400.0,
    family: Family::Sans,
    line_height: 0.0,
    tracking: 0.0,
    variations: "",
    features: "",
    optical_size: OpticalSize::Auto,
    italic: false,
};

const SPAN: Span = Span {
    start: 1,
    end: 5,
    weight: Some(600.0),
    mono: true,
    size: Some(13.0),
    color: Some(Color::WHITE),
    bg: Some(Color::BLACK),
    bg_pad: 2.0,
    underline: Some(Color::WHITE),
    italic: true,
};

const LAYER_SPEC: LayerSpec = LayerSpec {
    opacity: 0.75,
    blend: Blend::SourceOver,
    blur: 4.0,
    clip_radius: 8.0,
    clip_curve: ClipCurve::Continuous,
};

#[test]
fn run_options_exhaustive_literal_compiles() {
    let RunOptions { accessory, cpu_first } = RUN_OPTIONS;
    assert!(accessory);
    assert_eq!(cpu_first, CpuFirst::Only);
    assert_eq!(RunOptions::new().accessory(true).cpu_first(CpuFirst::Only), RUN_OPTIONS);
    assert_eq!(RunOptions::default(), RunOptions::new());
}

#[test]
fn scroll_spec_exhaustive_literal_compiles() {
    let ScrollSpec { stick_bottom } = SCROLL_SPEC;
    assert!(stick_bottom);
}

#[test]
fn text_style_exhaustive_literal_compiles() {
    let TextStyle {
        size,
        weight,
        family,
        line_height,
        tracking,
        variations,
        features,
        optical_size,
        italic,
    } = TEXT_STYLE;
    assert_eq!(size, 13.0);
    assert_eq!(weight, 400.0);
    assert_eq!(family, Family::Sans);
    assert_eq!(line_height, 0.0);
    assert_eq!(tracking, 0.0);
    assert_eq!(variations, "");
    assert_eq!(features, "");
    assert_eq!(optical_size, OpticalSize::Auto);
    assert!(!italic);
}

#[test]
fn span_exhaustive_literal_compiles() {
    let Span {
        start,
        end,
        weight,
        mono,
        size,
        color,
        bg,
        bg_pad,
        underline,
        italic,
    } = SPAN;
    assert_eq!((start, end), (1, 5));
    assert_eq!(weight, Some(600.0));
    assert!(mono);
    assert_eq!(size, Some(13.0));
    assert_eq!(color, Some(Color::WHITE));
    assert_eq!(bg, Some(Color::BLACK));
    assert_eq!(bg_pad, 2.0);
    assert_eq!(underline, Some(Color::WHITE));
    assert!(italic);
}

#[cfg(feature = "media")]
#[test]
fn byte_frame_exhaustive_literal_compiles() {
    let frame = ByteFrame {
        width: 2,
        height: 2,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0u8; 16], Vec::new()],
    };
    let ByteFrame { width, height, format, color, planes } = frame;
    assert_eq!((width, height), (2, 2));
    assert_eq!(format, Format::Bgra);
    assert_eq!(color, ColorInfo::default());
    assert_eq!(planes[0].len(), 16);
    assert!(planes[1].is_empty());
}

#[cfg(feature = "media")]
#[test]
fn surface_draw_exhaustive_literal_compiles() {
    let draw = SurfaceDraw {
        surface: NativeSurface::default(),
        fit: SurfaceFit::Fit,
        place: SurfacePlace::CENTRED,
        filter: ImageFilter::Linear,
        before_instance: 3,
        rect: [0.0, 0.0, 64.0, 32.0],
        radii: [4.0; 4],
        clip: [0.0, 0.0, 64.0, 32.0],
        fade: [0; 4],
        opacity: 1.0,
    };
    let SurfaceDraw { surface, fit, place, filter, before_instance, rect, radii, clip, fade, opacity } = draw;
    assert_eq!(surface.counts(), (0, 0));
    assert_eq!(fit, SurfaceFit::Fit);
    assert_eq!(place, SurfacePlace::CENTRED);
    assert_eq!(filter, ImageFilter::Linear);
    assert_eq!(before_instance, 3);
    assert_eq!(rect, [0.0, 0.0, 64.0, 32.0]);
    assert_eq!(radii, [4.0; 4]);
    assert_eq!(clip, [0.0, 0.0, 64.0, 32.0]);
    assert_eq!(fade, [0; 4]);
    assert_eq!(opacity, 1.0);
    let defaults = SurfaceDraw::new(surface, [1.0, 2.0, 64.0, 32.0]);
    assert_eq!(defaults.fit, SurfaceFit::Fit);
    assert_eq!(defaults.place, SurfacePlace::CENTRED);
    assert_eq!(defaults.filter, ImageFilter::Linear);
    assert_eq!(defaults.before_instance, 0);
    assert_eq!(defaults.radii, [0.0; 4]);
    assert_eq!(defaults.clip, rune::render::NO_CLIP);
    assert_eq!(defaults.fade, [0; 4]);
    assert_eq!(defaults.opacity, 1.0);
}

#[test]
fn layer_spec_exhaustive_literal_compiles() {
    let LayerSpec { opacity, blend, blur, clip_radius, clip_curve } = LAYER_SPEC;
    assert_eq!(opacity, 0.75);
    assert_eq!(blend, Blend::SourceOver);
    assert_eq!(blur, 4.0);
    assert_eq!(clip_radius, 8.0);
    assert_eq!(clip_curve, ClipCurve::Continuous);
    let defaults = LayerSpec::default();
    assert_eq!(defaults.opacity, 1.0);
    assert_eq!(defaults.blend, Blend::SourceOver);
    assert_eq!(defaults.blur, 0.0);
    assert_eq!(defaults.clip_radius, 0.0);
    assert_eq!(defaults.clip_curve, ClipCurve::Circular);
}
