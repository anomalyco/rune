//! Per-style fill parameter structs, presets, and catalog parameter tables.

use std::f32::consts::PI;

use super::{DitherPattern, FillAnchor, FillInput, GradientKind, MAX_STOPS, Stops};
use crate::catalog::*;
use crate::{Rgb, rgb};

/// Declares one fill style's `*Params` struct, `Default`, primary + secondary preset constructors,
/// optional `.anchor(...)` builder, and `params!` catalog descriptor from one field list.
macro_rules! fill_style {
    (
        $(#[$meta:meta])*
        pub struct $ty:ident $([anchor: $anchor_doc:literal])? {
            $($(#[$fmeta:meta])* pub $field:ident : $fty:ty = $dval:expr => $label:literal : $kind:expr),* $(,)?
        }
        presets {
            $(#[$pmeta:meta])*
            default fn $primary:ident();
            $($(#[$vmeta:meta])* fn $variant:ident() { $($vfield:ident : $vval:expr),* $(,)? })*
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct $ty {
            $($(#[$fmeta])* pub $field: $fty,)*
        }

        impl Default for $ty {
            fn default() -> Self { Self::$primary() }
        }

        impl $ty {
            $(#[$pmeta])*
            pub fn $primary() -> Self {
                Self { $($field: $dval),* }
            }
            $(
                #[doc = $anchor_doc]
                pub fn anchor(mut self, anchor: FillAnchor) -> Self {
                    self.anchor = anchor;
                    self
                }
            )?
            $(
                $(#[$vmeta])*
                pub fn $variant() -> Self {
                    Self { $($vfield: $vval,)* ..Self::$primary() }
                }
            )*
        }

        params!($ty { $($field: $label => $kind),* });
    };
}

fill_style! {
    /// Polished metal reflecting a studio: a soft overhead key light, a strip light, a bright sky
    /// that falls to a hard horizon over a dark floor. The face is gently domed so the horizon
    /// crosses it, the rim rolls off over `bevel`, and the surface flows like liquid.
    /// As a border (`.border(w)`) it is a round tube.
    pub struct LiquidMetalParams [anchor: "`LiquidMetalParams::chrome().anchor(FillAnchor::Element)`."] {
        /// Reflectance at normal incidence: near white for chrome, warm for gold.
        pub tint: Rgb = rgb(0xe9ecf0) => "Tint": ParamKind::Color,
        /// The studio lights' colour.
        pub light: Rgb = rgb(0xffffff) => "Light": ParamKind::Color,
        /// How far the surface ripples (0 = a still, polished slab).
        pub flow: f32 = 0.6 => "Flow": num(0.0, 1.5, 0.01, Unit::None),
        /// Ripple size, pt.
        pub scale: f32 = 100.0 => "Scale": num(16.0, 480.0, 1.0, Unit::Pt),
        pub speed: f32 = 0.35 => "Speed": num(0.0, 2.0, 0.01, Unit::PerSecond),
        /// Width of the rolled rim, pt.
        pub bevel: f32 = 14.0 => "Bevel": num(0.0, 48.0, 0.5, Unit::Pt),
        /// How domed the face is: 0 flat (one reflection everywhere), 1 strongly curved.
        pub dome: f32 = 0.55 => "Dome": num(0.0, 1.0, 0.01, Unit::Fraction),
        /// Tilt of the studio around the view axis, radians.
        pub angle: f32 = -0.12 => "Angle": num(-PI, PI, 0.01, Unit::Radians),
        /// Thin-film colour where the surface bends hardest.
        pub iridescence: f32 = 0.08 => "Iridescence": num(0.0, 1.0, 0.01, Unit::Fraction),
        /// 1 = studio as lit; higher deepens the floor and sharpens the lights.
        pub contrast: f32 = 1.0 => "Contrast": num(0.5, 2.0, 0.01, Unit::None),
        /// Where the ripples are pinned: `World` (default) flows one surface across neighbouring
        /// shapes; `Element` gives every shape of the same size its own identical copy, so a row of
        /// keys matches.
        pub anchor: FillAnchor = FillAnchor::World => "Anchor": ParamKind::Choice(FillAnchor::CHOICES),
    }
    presets {
        default fn chrome();
        fn gold() { tint: rgb(0xf3c56b), light: rgb(0xfff4dc), iridescence: 0.0 }
        fn rose() { tint: rgb(0xf2b7a2), light: rgb(0xfff0ea), iridescence: 0.05 }
        fn gunmetal() { tint: rgb(0x8d949e), light: rgb(0xe8f0ff), contrast: 1.35, iridescence: 0.12 }
    }
}

fill_style! {
    /// Moulded plastic under one soft light: a diffuse base in `color`, a specular highlight that is
    /// small and bright when glossy and broad and faint when matte, the dome's curvature shading, a
    /// rim rolled over `bevel` that catches the light, and a faint reflection at grazing angles. The
    /// face's flat centre shows `color`. Uses liquid metal's dome and bevel; it never animates.
    pub struct PlasticParams {
        pub color: Rgb = rgb(0xece8de) => "Colour": ParamKind::Color,
        /// 0 polished, 1 matte: the highlight's size and softness.
        pub roughness: f32 = 0.15 => "Roughness": num(0.05, 1.0, 0.01, Unit::Fraction),
        /// How curved the face is: positive bulges, negative is dished like a keycap's top.
        pub dome: f32 = 0.35 => "Dome": num(-1.0, 1.0, 0.01, Unit::None),
        /// Width of the rolled rim, pt.
        pub bevel: f32 = 6.0 => "Bevel": num(0.0, 48.0, 0.5, Unit::Pt),
        /// Where the light comes from, radians around the view axis: 0 from above, negative from the left.
        pub angle: f32 = -0.5 => "Light angle": num(-PI, PI, 0.01, Unit::Radians),
    }
    presets {
        default fn glossy();
        fn matte() { color: rgb(0x2e3036), roughness: 0.8 }
        /// A matte face dished like a keycap's top.
        fn dished() { color: rgb(0xd8d2c4), roughness: 0.7, dome: -0.45 }
    }
}

const MESH_POINTS: [[f32; 2]; MAX_STOPS] = [[0.12, 0.18], [0.86, 0.12], [0.5, 0.55], [0.14, 0.9], [0.9, 0.86], [0.62, 0.3]];

fill_style! {
    /// Colours pinned to points that drift slowly, blended smoothly in OKLab.
    pub struct MeshGradientParams {
        pub colors: Stops = Stops::hex(&[0x2b1b5a, 0xff6f91, 0xffc46b, 0x6a4cff, 0xff9a5a])
            => "Colours": ParamKind::Colors { min: 2, max: MAX_STOPS },
        /// Each colour's rest point, 0..1 across the shape's rect.
        pub points: [[f32; 2]; MAX_STOPS] = MESH_POINTS => "Points": ParamKind::Points { max: MAX_STOPS },
        /// How far the points wander from rest, as a fraction of the rect.
        pub drift: f32 = 0.12 => "Drift": num(0.0, 0.4, 0.01, Unit::Fraction),
        pub speed: f32 = 0.25 => "Speed": num(0.0, 2.0, 0.01, Unit::PerSecond),
        /// 1 = wide soft blends; higher keeps each colour to its own region.
        pub sharpness: f32 = 1.6 => "Sharpness": num(0.5, 4.0, 0.01, Unit::None),
        /// Organic bend of the blend field.
        pub warp: f32 = 0.35 => "Warp": num(0.0, 1.0, 0.01, Unit::None),
    }
    presets {
        default fn dusk();
        fn lagoon() { colors: Stops::hex(&[0x0b3d5c, 0x2ec4b6, 0xcbf3f0, 0x1b6ca8]) }
        fn orchid() { colors: Stops::hex(&[0xf9d5e5, 0xc06c84, 0x6c5b7b, 0xf8b195, 0x355c7d, 0xeeac99]), sharpness: 2.0 }
        fn graphite() { colors: Stops::hex(&[0x15171c, 0x3a3f4b, 0x8a93a3, 0x22262e]), drift: 0.08, warp: 0.2 }
    }
}

fill_style! {
    /// Ordered dithering of a tone into a palette, in square pixels anchored to the shape.
    pub struct DitherParams {
        pub pattern: DitherPattern = DitherPattern::Bayer4 => "Pattern": ParamKind::Choice(DitherPattern::CHOICES),
        pub input: FillInput = FillInput::Linear => "Input": ParamKind::Choice(FillInput::CHOICES),
        /// Dark to light. Two colours is one-bit; more is a palette.
        pub colors: Stops = Stops::hex(&[0x14161c, 0xe8e4d8]) => "Colours": ParamKind::Colors { min: 2, max: MAX_STOPS },
        /// Size of one dither pixel, pt.
        pub pixel: f32 = 2.0 => "Pixel": num(0.5, 16.0, 0.5, Unit::Pt),
        /// Linear input: ramp direction, radians.
        pub angle: f32 = 0.6 => "Angle": num(-PI, PI, 0.01, Unit::Radians),
        /// Noise input: feature size, pt.
        pub scale: f32 = 90.0 => "Noise scale": num(8.0, 400.0, 1.0, Unit::Pt),
        /// Noise input: drift speed.
        pub speed: f32 = 0.2 => "Speed": num(0.0, 2.0, 0.01, Unit::PerSecond),
        /// Shifts the tone before quantising (-1..1).
        pub bias: f32 = 0.0 => "Bias": num(-1.0, 1.0, 0.01, Unit::None),
        pub contrast: f32 = 1.0 => "Contrast": num(0.2, 4.0, 0.01, Unit::None),
    }
    presets {
        /// One-bit Bayer 4×4 over a diagonal ramp.
        default fn bayer();
        /// Four greens, Bayer 8×8, over drifting noise.
        fn handheld() { pattern: DitherPattern::Bayer8, input: FillInput::Noise, colors: Stops::hex(&[0x0f380f, 0x306230, 0x8bac0f, 0x9bbc0f]), pixel: 3.0 }
        /// Blue-noise one-bit over a radial ramp.
        fn grain() { pattern: DitherPattern::BlueNoise, input: FillInput::Radial, colors: Stops::hex(&[0x1b1530, 0xffd7a8]), pixel: 1.0 }
        /// Re-tones whatever is behind the layer in two inks.
        fn backdrop() { pattern: DitherPattern::Bayer4, input: FillInput::Backdrop, colors: Stops::hex(&[0x101418, 0xf2efe6]), pixel: 2.0, contrast: 1.35, bias: -0.1 }
    }
}

fill_style! {
    /// A linear, radial or conic gradient whose colours scatter into film grain. A conic gradient
    /// loops: its last colour blends back into the first.
    pub struct GrainGradientParams {
        pub kind: GradientKind = GradientKind::Linear => "Kind": ParamKind::Choice(GradientKind::CHOICES),
        pub colors: Stops = Stops::hex(&[0x1a0b2e, 0xc2185b, 0xff8a3d, 0xffe1a8])
            => "Colours": ParamKind::Colors { min: 2, max: MAX_STOPS },
        /// Linear: direction; conic: start, radians.
        pub angle: f32 = 1.2 => "Angle": num(-PI, PI, 0.01, Unit::Radians),
        /// Radial and conic centre, 0..1 across the rect.
        pub center: [f32; 2] = [0.5, 0.5] => "Centre": ParamKind::Point,
        /// How far grain scatters the gradient and its brightness (0..1).
        pub amount: f32 = 0.4 => "Grain": num(0.0, 1.0, 0.01, Unit::Fraction),
        /// Grain size, pt.
        pub size: f32 = 0.5 => "Grain size": num(0.5, 8.0, 0.25, Unit::Pt),
        /// One grain value for all channels; off gives colour grain.
        pub mono: bool = true => "Mono": ParamKind::Toggle,
        /// Grain re-rolls per second (0 = static).
        pub fps: f32 = 12.0 => "Grain rate": num(0.0, 30.0, 1.0, Unit::PerSecond),
    }
    presets {
        default fn ember();
        fn halo() { kind: GradientKind::Radial, colors: Stops::hex(&[0xe9f1ff, 0x7aa2ff, 0x2a2f7a, 0x0b0d1f]), center: [0.5, 0.35] }
        fn sweep() { kind: GradientKind::Conic, colors: Stops::hex(&[0x00c2a8, 0x3a86ff, 0x8338ec, 0xff006e, 0xffbe0b]), angle: -1.57, mono: false }
    }
}

fill_style! {
    /// Reeded glass over the backdrop: parallel convex ribs, each showing a squeezed, flipped strip of
    /// what is behind.
    pub struct FlutedGlassParams {
        /// Rib width, pt.
        pub rib: f32 = 14.0 => "Rib width": num(2.0, 64.0, 0.5, Unit::Pt),
        /// Rib direction, radians (0 = vertical ribs).
        pub angle: f32 = 0.0 => "Angle": num(-PI, PI, 0.01, Unit::Radians),
        /// How far each rib bends the image sideways, pt.
        pub refraction: f32 = 9.0 => "Refraction": num(0.0, 40.0, 0.5, Unit::Pt),
        /// 0..1: clear to frosted (reads the blurred backdrop like a frosted lens).
        pub frost: f32 = 0.0 => "Frost": num(0.0, 1.0, 0.01, Unit::Fraction),
        /// Colour split toward the rib edges.
        pub dispersion: f32 = 0.15 => "Dispersion": num(0.0, 1.0, 0.01, Unit::Fraction),
        /// Sheen along each rib's lit side.
        pub highlight: f32 = 0.5 => "Highlight": num(0.0, 1.0, 0.01, Unit::Fraction),
        pub tint: Rgb = rgb(0xffffff) => "Tint": ParamKind::Color,
        pub tint_amount: f32 = 0.0 => "Tint amount": num(0.0, 1.0, 0.01, Unit::Fraction),
    }
    presets {
        default fn reeded();
        fn fine() { rib: 6.0, refraction: 5.0 }
        fn frosted() { frost: 0.6 }
        fn wide() { rib: 32.0, refraction: 18.0, dispersion: 0.25 }
    }
}

fill_style! {
    /// Glossy blobs that drift and merge, over a base colour.
    pub struct MetaballParams {
        /// Blob colours (each blob takes one in turn).
        pub colors: Stops = Stops::hex(&[0xff5e3a, 0xff9a3c, 0xff2d6f])
            => "Colours": ParamKind::Colors { min: 1, max: MAX_STOPS },
        pub base: Rgb = rgb(0x1a0f1f) => "Base": ParamKind::Color,
        pub count: u32 = 6 => "Count": ParamKind::Count { min: 1, max: 8 },
        /// Blob radius as a fraction of the rect's shorter side.
        pub size: f32 = 0.2 => "Size": num(0.05, 0.5, 0.01, Unit::Fraction),
        pub speed: f32 = 0.4 => "Speed": num(0.0, 2.0, 0.01, Unit::PerSecond),
        /// Sheen on the blobs.
        pub gloss: f32 = 0.5 => "Gloss": num(0.0, 1.0, 0.01, Unit::Fraction),
    }
    presets {
        default fn lava();
        fn mint() { colors: Stops::hex(&[0x7cf2c4, 0x37d0e8, 0xb8f36b]), base: rgb(0x0d1b1e) }
    }
}

fill_style! {
    /// Colours stirred into a slow swirl (warped noise through a ramp).
    pub struct SwirlParams {
        pub colors: Stops = Stops::hex(&[0x0b1026, 0x3b2c85, 0x2fb3c9, 0xf2f6ff])
            => "Colours": ParamKind::Colors { min: 2, max: MAX_STOPS },
        /// Feature size, pt.
        pub scale: f32 = 140.0 => "Scale": num(16.0, 480.0, 1.0, Unit::Pt),
        pub speed: f32 = 0.2 => "Speed": num(0.0, 2.0, 0.01, Unit::PerSecond),
        /// Twist around the centre, turns at the middle.
        pub twist: f32 = 0.6 => "Twist": num(-2.0, 2.0, 0.01, Unit::None),
        /// How much the noise folds into itself.
        pub warp: f32 = 1.0 => "Warp": num(0.0, 2.5, 0.01, Unit::None),
    }
    presets {
        default fn ink();
        fn marble() { colors: Stops::hex(&[0xf4f1ea, 0xc9c2b4, 0x6f6a61, 0xf4f1ea]), scale: 90.0, twist: 0.3, warp: 1.6 }
    }
}

fill_style! {
    /// Cells around drifting seed points, with optional seams.
    pub struct VoronoiParams {
        pub colors: Stops = Stops::hex(&[0x1f2a44, 0x2c3e66, 0x3d5a8a, 0x5577b0])
            => "Colours": ParamKind::Colors { min: 1, max: MAX_STOPS },
        /// Seam colour.
        pub edge_color: Rgb = rgb(0x0b0f1a) => "Seam colour": ParamKind::Color,
        /// Cell size, pt.
        pub scale: f32 = 36.0 => "Cell size": num(6.0, 200.0, 1.0, Unit::Pt),
        pub speed: f32 = 0.25 => "Speed": num(0.0, 2.0, 0.01, Unit::PerSecond),
        /// Seam width, pt (0 = none).
        pub edge: f32 = 1.5 => "Seam": num(0.0, 8.0, 0.25, Unit::Pt),
        /// Shading toward each cell's rim (0 = flat cells).
        pub depth: f32 = 0.4 => "Depth": num(0.0, 1.0, 0.01, Unit::Fraction),
    }
    presets {
        default fn cells();
        fn stained() { colors: Stops::hex(&[0xd7263d, 0xf46036, 0x2e294e, 0x1b998b, 0xc5d86d]), edge_color: rgb(0x111111), scale: 20.0, edge: 2.0, depth: 0.25 }
    }
}

fill_style! {
    /// Layered bands of colour with rolling, swaying edges.
    pub struct WaveParams {
        /// One band per colour, back to front.
        pub colors: Stops = Stops::hex(&[0xbfe7ff, 0x5fb3e8, 0x2a7bbf, 0x154a85, 0x0a2649])
            => "Colours": ParamKind::Colors { min: 2, max: MAX_STOPS },
        /// Edge height, as a fraction of the rect.
        pub amplitude: f32 = 0.05 => "Amplitude": num(0.0, 0.25, 0.005, Unit::Fraction),
        /// Crests across the rect.
        pub frequency: f32 = 1.6 => "Frequency": num(0.2, 6.0, 0.05, Unit::None),
        pub speed: f32 = 0.4 => "Speed": num(0.0, 2.0, 0.01, Unit::PerSecond),
        /// Direction the bands stack along, radians (0 = top to bottom).
        pub angle: f32 = 0.0 => "Angle": num(-PI, PI, 0.01, Unit::Radians),
        /// Edge softness, as a fraction of the rect.
        pub softness: f32 = 0.006 => "Softness": num(0.0, 0.1, 0.001, Unit::Fraction),
    }
    presets {
        default fn sea();
        fn dunes() { colors: Stops::hex(&[0xfde6c4, 0xf4b77c, 0xe08a4f, 0xb35a3a, 0x6e3226]), amplitude: 0.07, frequency: 1.1, speed: 0.15 }
    }
}

fill_style! {
    /// Print-style dots on a rotated grid, sized by a tone.
    pub struct HalftoneParams {
        pub input: FillInput = FillInput::Radial => "Input": ParamKind::Choice(FillInput::CHOICES),
        pub ink: Rgb = rgb(0x1b1b1f) => "Ink": ParamKind::Color,
        /// The colour between the dots.
        pub base: Rgb = rgb(0xf1ece1) => "Base": ParamKind::Color,
        /// Dot pitch, pt.
        pub cell: f32 = 6.0 => "Dot pitch": num(2.0, 32.0, 0.5, Unit::Pt),
        /// Screen angle, radians.
        pub angle: f32 = 0.785 => "Screen angle": num(-PI, PI, 0.01, Unit::Radians),
        /// Linear input: ramp direction, radians.
        pub ramp_angle: f32 = 0.6 => "Ramp angle": num(-PI, PI, 0.01, Unit::Radians),
        /// Noise input: feature size, pt.
        pub scale: f32 = 90.0 => "Noise scale": num(8.0, 400.0, 1.0, Unit::Pt),
        pub speed: f32 = 0.2 => "Speed": num(0.0, 2.0, 0.01, Unit::PerSecond),
        pub bias: f32 = 0.0 => "Bias": num(-1.0, 1.0, 0.01, Unit::None),
        pub contrast: f32 = 1.0 => "Contrast": num(0.2, 4.0, 0.01, Unit::None),
    }
    presets {
        default fn print();
        /// Re-screens whatever is behind the layer.
        fn backdrop() { input: FillInput::Backdrop, cell: 4.0 }
    }
}