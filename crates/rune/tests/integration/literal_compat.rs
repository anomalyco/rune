use rune::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface, SurfaceDraw, SurfaceFit};
use rune::render::{Blend, LayerSpec};
use rune::{Family, OpticalSize, RunOptions, ScrollSpec, Span, TextStyle};

// External consumers construct these structs as exhaustive literals (no `..default`).
// Adding any field (pub or private) must fail compilation here across every platform.
const RUN_OPTIONS: RunOptions = RunOptions { accessory: false };

const SCROLL_SPEC: ScrollSpec = ScrollSpec { stick_bottom: false };

const SPAN: Span = Span {
    start: 0,
    end: 4,
    weight: None,
    mono: false,
    size: None,
    color: None,
    bg: None,
    bg_pad: 0.0,
    underline: None,
    italic: false,
};

const LAYER_SPEC: LayerSpec = LayerSpec {
    opacity: 1.0,
    blend: Blend::SourceOver,
    blur: 0.0,
    clip_radius: 0.0,
};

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

#[test]
fn literal_compat_structs_keep_exhaustive_literal_api() {
    let RunOptions { accessory } = RUN_OPTIONS;
    assert!(!accessory);
    assert_eq!(RUN_OPTIONS.accessory, RunOptions::default().accessory);

    let ScrollSpec { stick_bottom } = SCROLL_SPEC;
    assert!(!stick_bottom);
    assert_eq!(SCROLL_SPEC, ScrollSpec::default());

    let Span { start, end, weight, mono, size, color, bg, bg_pad, underline, italic } = SPAN;
    assert_eq!((start, end, weight, mono, size, color, bg, bg_pad, underline, italic),
        (0, 4, None, false, None, None, None, 0.0, None, false));
    assert_eq!(SPAN, Span::new(0, 4));

    let frame = ByteFrame {
        width: 1,
        height: 1,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0, 0, 0, 255], Vec::new()],
    };
    let ByteFrame { width, height, format, color, planes } = frame;
    assert_eq!((width, height, format, color), (1, 1, Format::Bgra, ColorInfo::default()));
    assert_eq!((planes[0].len(), planes[1].len()), (4, 0));

    let draw = SurfaceDraw {
        surface: NativeSurface::new(),
        fit: SurfaceFit::Fit,
        before_instance: 0,
        rect: [0.0, 0.0, 16.0, 16.0],
        radii: [0.0; 4],
        clip: [0.0, 0.0, 16.0, 16.0],
        fade: [0; 4],
        opacity: 1.0,
    };
    let SurfaceDraw { surface, fit, before_instance, rect, radii, clip, fade, opacity } = draw;
    assert_eq!(surface.counts(), (0, 0));
    assert_eq!((fit, before_instance, rect, radii, clip, fade, opacity),
        (SurfaceFit::Fit, 0, [0.0, 0.0, 16.0, 16.0], [0.0; 4], [0.0, 0.0, 16.0, 16.0], [0; 4], 1.0));

    let LayerSpec { opacity, blend, blur, clip_radius } = LAYER_SPEC;
    let default_layer = LayerSpec::default();
    assert_eq!((opacity, blend, blur, clip_radius),
        (default_layer.opacity, default_layer.blend, default_layer.blur, default_layer.clip_radius));

    let TextStyle {
        size, weight, family, line_height, tracking, variations, features, optical_size, italic,
    } = TEXT_STYLE;
    assert_eq!((size, weight, family, line_height, tracking, variations, features, optical_size, italic),
        (13.0, 400.0, Family::Sans, 0.0, 0.0, "", "", OpticalSize::Auto, false));
    assert_eq!(TEXT_STYLE, TextStyle::new(13.0, 400.0));
}
