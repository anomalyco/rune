//! The fill catalog: each fill style's id, display name, params (with ranges and units) and named
//! presets, plus generic get/set by param id and Rust emission. A tool can build its style list,
//! inspector and code output from this instead of keeping its own schema.
//!
//! Param ids are the Rust field names, so `FillParams::to_rust` can write struct literals.

use std::fmt::Write;

use crate::*;

/// How a number reads in an inspector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    None,
    /// Points.
    Pt,
    /// Radians (show as degrees).
    Radians,
    /// 0..1 of something (show as a percentage).
    Fraction,
    /// Per second (speeds, rates).
    PerSecond,
}

/// One option of a choice param.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: &'static str,
    pub name: &'static str,
    /// The Rust path of the variant, for emitted code.
    pub rust: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParamKind {
    /// A float; `step` is a sensible slider step.
    Number { min: f32, max: f32, step: f32, unit: Unit },
    /// A whole number.
    Count { min: u32, max: u32 },
    Toggle,
    Choice(&'static [Choice]),
    Color,
    /// An ordered colour list (`Stops`).
    Colors { min: usize, max: usize },
    /// A point in the shape's rect, 0..1 on each axis.
    Point,
    /// Up to `max` points in the shape's rect (one per colour of a `Colors` param).
    Points { max: usize },
}

/// A tunable param. Its default is whatever the style's `Default` (or a preset) holds: read it
/// with `FillParams::get`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Param {
    /// The Rust field name.
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ParamKind,
}

/// A param's value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Number(f32),
    Count(u32),
    Toggle(bool),
    /// Index into the param's `Choice` list.
    Choice(usize),
    Color(Rgb),
    Colors(Stops),
    Point([f32; 2]),
    Points([[f32; 2]; MAX_STOPS]),
}

/// A named starting point for a style.
#[derive(Clone, Copy)]
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    /// The Rust expression that builds it, for emitted code.
    pub rust: &'static str,
    pub(crate) make: fn() -> FillStyle,
}

impl Preset {
    pub fn style(&self) -> FillStyle {
        (self.make)()
    }
    pub fn fill(&self) -> FillParams {
        FillParams::new(self.style())
    }
}

impl std::fmt::Debug for Preset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Preset").field("id", &self.id).finish()
    }
}

/// A fill style as a catalog entry.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct StyleInfo {
    /// Stable id, snake_case (`"liquid_metal"`).
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
    /// The params type, for emitted code.
    pub rust: &'static str,
    /// The style's own params, in inspector order. `FillParams::COMMON` applies to every style.
    pub params: &'static [Param],
    /// Named presets; the first is the style's `Default`.
    pub presets: &'static [Preset],
    /// Whether the style may read the backdrop (always for glass; for some inputs otherwise).
    /// `Fx::needs_backdrop` gives the answer for a given set of params.
    pub reads_backdrop: bool,
}

impl StyleInfo {
    pub fn preset(&self, id: &str) -> Option<&'static Preset> {
        self.presets.iter().find(|p| p.id == id)
    }
    /// The style with its default params.
    pub fn default_fill(&self) -> FillParams {
        self.presets[0].fill()
    }
}

/// Every fill style, in catalog order.
pub fn fill_styles() -> &'static [StyleInfo] {
    FILL_STYLES
}

pub fn fill_style(id: &str) -> Option<&'static StyleInfo> {
    FILL_STYLES.iter().find(|s| s.id == id)
}

// ---------------------------------------------------------------- values

pub(crate) trait ParamValue: Sized {
    fn to_value(&self) -> Value;
    fn from_value(v: Value) -> Option<Self>;
    fn rust(&self) -> String;
}

fn write_float(out: &mut String, v: f32) {
    let v = if v.is_finite() { v } else { 0.0 };
    write!(out, "{v:?}").ok();
}

fn float(v: f32) -> String {
    let mut out = String::with_capacity(12);
    write_float(&mut out, v);
    out
}

impl ParamValue for f32 {
    fn to_value(&self) -> Value {
        Value::Number(*self)
    }
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Number(x) if x.is_finite() => Some(x),
            Value::Count(n) => Some(n as f32),
            _ => None,
        }
    }
    fn rust(&self) -> String {
        float(*self)
    }
}

impl ParamValue for u32 {
    fn to_value(&self) -> Value {
        Value::Count(*self)
    }
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Count(n) => Some(n),
            Value::Number(x) if x.is_finite() => Some(x.round().max(0.0) as u32),
            _ => None,
        }
    }
    fn rust(&self) -> String {
        self.to_string()
    }
}

impl ParamValue for bool {
    fn to_value(&self) -> Value {
        Value::Toggle(*self)
    }
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Toggle(b) => Some(b),
            _ => None,
        }
    }
    fn rust(&self) -> String {
        // The literal itself, exact-size, without going through `Display`.
        let lit = if *self { "true" } else { "false" };
        lit.to_owned()
    }
}

impl Rgb {
    /// To sRGB hex (0xRRGGBB), rounding.
    pub fn hex(self) -> u32 {
        let e = |c: f32| (rune_motion::srgb_encode(c.clamp(0.0, 1.0)) * 255.0).round() as u32;
        (e(self.0[0]) << 16) | (e(self.0[1]) << 8) | e(self.0[2])
    }
}

impl ParamValue for Rgb {
    fn to_value(&self) -> Value {
        Value::Color(*self)
    }
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Color(c) => Some(c),
            _ => None,
        }
    }
    fn rust(&self) -> String {
        format!("rgb(0x{:06x})", self.hex())
    }
}

impl ParamValue for Stops {
    fn to_value(&self) -> Value {
        Value::Colors(*self)
    }
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Colors(s) => Some(s),
            _ => None,
        }
    }
    fn rust(&self) -> String {
        let slice = self.as_slice();
        let mut out = String::with_capacity(16 + slice.len() * 10);
        out.push_str("Stops::hex(&[");
        for (i, c) in slice.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write!(out, "0x{:06x}", c.hex()).ok();
        }
        out.push_str("])");
        out
    }
}

impl ParamValue for [f32; 2] {
    fn to_value(&self) -> Value {
        Value::Point(*self)
    }
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Point(p) if p[0].is_finite() && p[1].is_finite() => Some(p),
            _ => None,
        }
    }
    fn rust(&self) -> String {
        let mut out = String::with_capacity(24);
        out.push('[');
        write_float(&mut out, self[0]);
        out.push_str(", ");
        write_float(&mut out, self[1]);
        out.push(']');
        out
    }
}

impl ParamValue for [[f32; 2]; MAX_STOPS] {
    fn to_value(&self) -> Value {
        Value::Points(*self)
    }
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Points(p) if p.iter().flatten().all(|x| x.is_finite()) => Some(p),
            _ => None,
        }
    }
    fn rust(&self) -> String {
        let mut out = String::with_capacity(2 + self.len() * 16);
        out.push('[');
        for (i, p) in self.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push('[');
            write_float(&mut out, p[0]);
            out.push_str(", ");
            write_float(&mut out, p[1]);
            out.push(']');
        }
        out.push(']');
        out
    }
}

/// Choice params: an enum with a fixed list of options.
macro_rules! choices {
    ($ty:ident { $($v:ident = $id:literal $name:literal),* $(,)? }) => {
        impl $ty {
            pub const CHOICES: &'static [Choice] = &[$(Choice { id: $id, name: $name, rust: concat!(stringify!($ty), "::", stringify!($v)) }),*];
            const ALL: &'static [$ty] = &[$($ty::$v),*];
        }
        impl ParamValue for $ty {
            fn to_value(&self) -> Value {
                Value::Choice($ty::ALL.iter().position(|x| x == self).unwrap_or(0))
            }
            fn from_value(v: Value) -> Option<Self> {
                match v {
                    Value::Choice(i) => $ty::ALL.get(i).copied(),
                    _ => None,
                }
            }
            fn rust(&self) -> String {
                $ty::CHOICES[$ty::ALL.iter().position(|x| x == self).unwrap_or(0)].rust.to_string()
            }
        }
    };
}
pub(crate) use choices;

/// A params struct's table: `PARAMS` plus get/set/emit by field name.
macro_rules! params {
    ($ty:ident { $($field:ident : $name:literal => $kind:expr),* $(,)? }) => {
        impl $ty {
            pub const PARAMS: &'static [Param] = &[$(Param { id: stringify!($field), name: $name, kind: $kind }),*];
            pub(crate) fn get_param(&self, id: &str) -> Option<Value> {
                match id {
                    $(stringify!($field) => Some(ParamValue::to_value(&self.$field)),)*
                    _ => None,
                }
            }
            pub(crate) fn set_param(&mut self, id: &str, v: Value) -> bool {
                match id {
                    $(stringify!($field) => match ParamValue::from_value(v) {
                        Some(x) => { self.$field = x; true }
                        None => false,
                    },)*
                    _ => false,
                }
            }
            pub(crate) fn rust_field(&self, id: &str) -> Option<String> {
                match id {
                    $(stringify!($field) => Some(ParamValue::rust(&self.$field)),)*
                    _ => None,
                }
            }
        }
    };
}
pub(crate) use params;

pub(crate) const fn num(min: f32, max: f32, step: f32, unit: Unit) -> ParamKind {
    ParamKind::Number { min, max, step, unit }
}

// ---------------------------------------------------------------- FillParams by id

impl FillParams {
    /// Params every fill style has.
    pub const COMMON: &'static [Param] = &[
        Param { id: "border", name: "Border", kind: num(0.0, 32.0, 0.5, Unit::Pt) },
        Param { id: "intensity", name: "Intensity", kind: num(0.0, 1.0, 0.01, Unit::Fraction) },
    ];

    /// This style's catalog entry.
    pub fn info(&self) -> &'static StyleInfo {
        &FILL_STYLES[self.style.index()]
    }

    /// A param's value, common or the style's own, by id.
    pub fn get(&self, id: &str) -> Option<Value> {
        match id {
            "border" => Some(Value::Number(self.border)),
            "intensity" => Some(Value::Number(self.intensity)),
            _ => self.style.get_param(id),
        }
    }

    /// Set a param by id. False when the id is unknown or the value has the wrong kind.
    pub fn set(&mut self, id: &str, v: Value) -> bool {
        match (id, f32::from_value(v)) {
            ("border", Some(x)) => self.border = x,
            ("intensity", Some(x)) => self.intensity = x,
            ("border" | "intensity", None) => return false,
            _ => return self.style.set_param(id, v),
        }
        true
    }

    /// Rust that rebuilds these params: `Fx::fill(...)`, written against the closest preset.
    pub fn to_rust(&self) -> String {
        let info = self.info();
        let mut best: Option<(usize, &Preset, FillStyle)> = None;
        for p in info.presets {
            let base = p.style();
            let count = info
                .params
                .iter()
                .filter(|q| base.get_param(q.id) != self.style.get_param(q.id))
                .count();
            if best.as_ref().is_none_or(|b| count < b.0) {
                best = Some((count, p, base));
            }
        }
        let (count, preset, base) = best.expect("every style has a preset");
        let mut out = String::with_capacity(64 + count * 24);
        out.push_str("Fx::fill(");
        let mut wrote_field = false;
        if count > 0 {
            for q in info.params {
                if base.get_param(q.id) != self.style.get_param(q.id)
                    && let Some(v) = self.style.rust_field(q.id)
                {
                    if !wrote_field {
                        out.push_str(info.rust);
                        out.push_str(" { ");
                        wrote_field = true;
                    } else {
                        out.push_str(", ");
                    }
                    out.push_str(q.id);
                    out.push_str(": ");
                    out.push_str(&v);
                }
            }
        }
        if wrote_field {
            out.push_str(", ..");
            out.push_str(preset.rust);
            out.push_str(" }");
        } else {
            out.push_str(preset.rust);
        }
        if self.border != 0.0 {
            out.push_str(".border(");
            write_float(&mut out, self.border);
            out.push(')');
        }
        if self.intensity != 1.0 {
            out.push_str(".intensity(");
            write_float(&mut out, self.intensity);
            out.push(')');
        }
        out.push(')');
        out
    }
}

// ---------------------------------------------------------------- the table

macro_rules! presets {
    ($style:ident($ty:ident) { $($id:literal $name:literal => $f:ident),* $(,)? }) => {
        &[$(Preset { id: $id, name: $name, rust: concat!(stringify!($ty), "::", stringify!($f), "()"), make: || FillStyle::$style($ty::$f()) }),*]
    };
}

static FILL_STYLES: &[StyleInfo] = &[
    StyleInfo {
        id: "liquid_metal",
        name: "Liquid metal",
        summary: "Polished metal reflecting a studio, flowing like liquid. Works as a fill or a tube-like border.",
        rust: "LiquidMetalParams",
        params: LiquidMetalParams::PARAMS,
        presets: presets!(LiquidMetal(LiquidMetalParams) { "chrome" "Chrome" => chrome, "gold" "Gold" => gold, "rose" "Rose gold" => rose, "gunmetal" "Gunmetal" => gunmetal }),
        reads_backdrop: false,
    },
    StyleInfo {
        id: "mesh_gradient",
        name: "Mesh gradient",
        summary: "Up to six colours pinned to slowly drifting points, blended in OKLab.",
        rust: "MeshGradientParams",
        params: MeshGradientParams::PARAMS,
        presets: presets!(MeshGradient(MeshGradientParams) { "dusk" "Dusk" => dusk, "lagoon" "Lagoon" => lagoon, "orchid" "Orchid" => orchid, "graphite" "Graphite" => graphite }),
        reads_backdrop: false,
    },
    StyleInfo {
        id: "dither",
        name: "Dither",
        summary: "Bayer or blue-noise dithering of a ramp, noise, the backdrop or an image into a palette.",
        rust: "DitherParams",
        params: DitherParams::PARAMS,
        presets: presets!(Dither(DitherParams) { "bayer" "Bayer" => bayer, "handheld" "Handheld" => handheld, "grain" "Blue noise" => grain, "backdrop" "Backdrop" => backdrop }),
        reads_backdrop: true,
    },
    StyleInfo {
        id: "grain_gradient",
        name: "Grain gradient",
        summary: "A linear, radial or conic gradient scattered into film grain.",
        rust: "GrainGradientParams",
        params: GrainGradientParams::PARAMS,
        presets: presets!(GrainGradient(GrainGradientParams) { "ember" "Ember" => ember, "halo" "Halo" => halo, "sweep" "Sweep" => sweep }),
        reads_backdrop: false,
    },
    StyleInfo {
        id: "fluted_glass",
        name: "Fluted glass",
        summary: "Reeded glass over the backdrop: each rib shows a squeezed, flipped strip of what is behind.",
        rust: "FlutedGlassParams",
        params: FlutedGlassParams::PARAMS,
        presets: presets!(FlutedGlass(FlutedGlassParams) { "reeded" "Reeded" => reeded, "fine" "Fine" => fine, "frosted" "Frosted" => frosted, "wide" "Wide" => wide }),
        reads_backdrop: true,
    },
    StyleInfo {
        id: "metaballs",
        name: "Metaballs",
        summary: "Glossy blobs that drift and merge.",
        rust: "MetaballParams",
        params: MetaballParams::PARAMS,
        presets: presets!(Metaballs(MetaballParams) { "lava" "Lava" => lava, "mint" "Mint" => mint }),
        reads_backdrop: false,
    },
    StyleInfo {
        id: "swirl",
        name: "Swirl",
        summary: "Colours stirred into a slow swirl.",
        rust: "SwirlParams",
        params: SwirlParams::PARAMS,
        presets: presets!(Swirl(SwirlParams) { "ink" "Ink" => ink, "marble" "Marble" => marble }),
        reads_backdrop: false,
    },
    StyleInfo {
        id: "voronoi",
        name: "Voronoi",
        summary: "Cells around drifting seed points, with seams.",
        rust: "VoronoiParams",
        params: VoronoiParams::PARAMS,
        presets: presets!(Voronoi(VoronoiParams) { "cells" "Cells" => cells, "stained" "Stained glass" => stained }),
        reads_backdrop: false,
    },
    StyleInfo {
        id: "waves",
        name: "Waves",
        summary: "Layered bands of colour with rolling edges.",
        rust: "WaveParams",
        params: WaveParams::PARAMS,
        presets: presets!(Waves(WaveParams) { "sea" "Sea" => sea, "dunes" "Dunes" => dunes }),
        reads_backdrop: false,
    },
    StyleInfo {
        id: "halftone",
        name: "Halftone",
        summary: "Print dots on a rotated screen, sized by a ramp, noise, the backdrop or an image.",
        rust: "HalftoneParams",
        params: HalftoneParams::PARAMS,
        presets: presets!(Halftone(HalftoneParams) { "print" "Print" => print, "backdrop" "Backdrop" => backdrop }),
        reads_backdrop: true,
    },
    StyleInfo {
        id: "plastic",
        name: "Plastic",
        summary: "Moulded plastic under a soft light: glossy to matte, domed or dished, with a rolled rim.",
        rust: "PlasticParams",
        params: PlasticParams::PARAMS,
        presets: presets!(Plastic(PlasticParams) { "glossy" "Glossy" => glossy, "matte" "Matte" => matte, "dished" "Dished" => dished }),
        reads_backdrop: false,
    },
];

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
