//! Minimal zero-dependency shim exposing only the pure-Rust primitive types (`Color`, `Align`,
//! `LineCap`, `TextStyle`, `Span`, `Shape`, `DiagramPathSpec`, `PathCommand`, `PathBudget`) and
//! host text-measurement callbacks (`env.measure_text`, `env.measure_lines`) needed to compile
//! `rune-mermaid`'s diagram parsers, layout engine, and SVG serializer into a standalone
//! `wasm32-unknown-unknown` module with zero `wgpu`, `winit`, `parley`, or `wasm-bindgen` code.

#![deny(unsafe_op_in_unsafe_fn)]

use std::hash::{Hash, Hasher};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum LineCap {
    Butt,
    #[default]
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

#[inline]
fn hash_bits(x: f32) -> u32 {
    if x == 0.0 {
        0
    } else if x.is_nan() {
        f32::NAN.to_bits()
    } else {
        x.to_bits()
    }
}

impl Hash for Color {
    fn hash<H: Hasher>(&self, state: &mut H) {
        [self.r, self.g, self.b, self.a].map(hash_bits).hash(state);
    }
}

impl Color {
    pub const TRANSPARENT: Color = Color {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    #[allow(dead_code)]
    pub const WHITE: Color = Color {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    #[allow(dead_code)]
    pub const BLACK: Color = Color {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    #[inline]
    pub fn alpha(self, a: f32) -> Color {
        Color { a, ..self }
    }

    #[inline]
    pub fn to_oklab(self) -> [f32; 4] {
        let [l, a, b] = color::linear_to_oklab(self.r, self.g, self.b);
        [l, a, b, self.a]
    }

    #[inline]
    pub fn from_oklab([ll, aa, bb, alpha]: [f32; 4]) -> Color {
        let [r, g, b] = color::oklab_to_linear([ll, aa, bb]).map(|c| c.clamp(0.0, 1.0));
        Color {
            r,
            g,
            b,
            a: alpha.clamp(0.0, 1.0),
        }
    }
}

pub fn oklch(l: f32, c: f32, h: f32) -> Color {
    oklcha(l, c, h, 1.0)
}

pub fn oklcha(l: f32, c: f32, h: f32, a: f32) -> Color {
    if c == 0.0 {
        return Color::from_oklab([l, 0.0, 0.0, a]);
    }
    let (s, co) = h.to_radians().sin_cos();
    Color::from_oklab([l, c * co, c * s, a])
}

pub mod color {
    use super::Color;

    #[inline]
    pub fn srgb_decode(c: f32) -> f32 {
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    #[inline]
    pub fn srgb_encode(c: f32) -> f32 {
        if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    }

    #[inline]
    pub(crate) fn linear_to_oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
        let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
        let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
        let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
        [
            0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
            1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
            0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
        ]
    }

    #[inline]
    pub(crate) fn oklab_to_linear([ll, a, b]: [f32; 3]) -> [f32; 3] {
        if a == 0.0 && b == 0.0 {
            let y = ll * ll * ll;
            let y = if y == 0.0 { 0.0 } else { y };
            return [y, y, y];
        }
        let l = ll + 0.396_337_78 * a + 0.215_803_76 * b;
        let m = ll - 0.105_561_346 * a - 0.063_854_17 * b;
        let s = ll - 0.089_484_18 * a - 1.291_485_5 * b;
        let (l, m, s) = (l * l * l, m * m * m, s * s * s);
        [
            4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
            -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
            -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
        ]
    }

    pub fn hex(s: &str) -> Option<Color> {
        let h = s.strip_prefix('#')?;
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let p = |i: usize| {
            u8::from_str_radix(h.get(i..i + 2)?, 16)
                .ok()
                .map(|v| v as f32 / 255.0)
        };
        let (r, g, b, a) = match h.len() {
            3 => {
                let q = |i: usize| {
                    u8::from_str_radix(h.get(i..i + 1)?, 16)
                        .ok()
                        .map(|v| (v * 17) as f32 / 255.0)
                };
                (q(0)?, q(1)?, q(2)?, 1.0)
            }
            6 => (p(0)?, p(2)?, p(4)?, 1.0),
            8 => (p(0)?, p(2)?, p(4)?, p(6)?),
            _ => return None,
        };
        Some(Color {
            r: srgb_decode(r),
            g: srgb_decode(g),
            b: srgb_decode(b),
            a,
        })
    }
}

pub mod tok {
    use std::hash::{Hash, Hasher};

    use super::hash_bits;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
    pub enum Family {
        #[default]
        Sans,
        Mono,
        Named(&'static str),
        SystemMono,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub enum OpticalSize {
        #[default]
        Auto,
        FontDefault,
        Fixed(f32),
    }

    impl Hash for OpticalSize {
        fn hash<H: Hasher>(&self, state: &mut H) {
            std::mem::discriminant(self).hash(state);
            if let OpticalSize::Fixed(size) = self {
                hash_bits(*size).hash(state);
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct TextStyle {
        pub size: f32,
        pub weight: f32,
        pub family: Family,
        pub line_height: f32,
        pub tracking: f32,
        pub variations: &'static str,
        pub features: &'static str,
        pub optical_size: OpticalSize,
        pub italic: bool,
    }

    impl Hash for TextStyle {
        fn hash<H: Hasher>(&self, state: &mut H) {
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
            } = *self;
            [size, weight, line_height, tracking]
                .map(hash_bits)
                .hash(state);
            (family, variations, features, optical_size, italic).hash(state);
        }
    }

    impl TextStyle {
        #[allow(dead_code)]
        pub const fn new(size: f32, weight: f32) -> TextStyle {
            TextStyle {
                size,
                weight,
                family: Family::Sans,
                line_height: 0.0,
                tracking: 0.0,
                variations: "",
                features: "",
                optical_size: OpticalSize::Auto,
                italic: false,
            }
        }

        #[allow(dead_code)]
        pub const fn lh(self, line_height: f32) -> TextStyle {
            TextStyle {
                line_height,
                ..self
            }
        }
    }
}

pub use tok::TextStyle;

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub mono: bool,
    pub size: Option<f32>,
    pub bg: Option<Color>,
    pub bg_pad: f32,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            mono: false,
            size: None,
            bg: None,
            bg_pad: 0.0,
        }
    }

    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }
}

pub mod shape {
    use std::hash::{Hash, Hasher};

    use super::{Color, LineCap, hash_bits};

    const KAPPA: f32 = 0.552_284_8;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum PathCommand {
        MoveTo([f32; 2]),
        LineTo([f32; 2]),
        QuadTo([f32; 2], [f32; 2]),
        CubicTo([f32; 2], [f32; 2], [f32; 2]),
        Close,
    }

    impl PathCommand {
        #[inline]
        fn is_finite(self) -> bool {
            let ok = |p: [f32; 2]| p[0].is_finite() && p[1].is_finite();
            match self {
                Self::MoveTo(p) | Self::LineTo(p) => ok(p),
                Self::QuadTo(c, p) => ok(c) && ok(p),
                Self::CubicTo(c1, c2, p) => ok(c1) && ok(c2) && ok(p),
                Self::Close => true,
            }
        }

        #[inline]
        fn visit_points(self, mut f: impl FnMut([f32; 2])) {
            match self {
                Self::MoveTo(p) | Self::LineTo(p) => f(p),
                Self::QuadTo(c, p) => {
                    f(c);
                    f(p);
                }
                Self::CubicTo(c1, c2, p) => {
                    f(c1);
                    f(c2);
                    f(p);
                }
                Self::Close => {}
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct PathBudget {
        pub max_curves_per_band: usize,
        pub max_total_curves: usize,
        pub max_projected_area_px: f32,
        pub max_record_texels: usize,
        pub min_store_headroom_texels: usize,
    }

    impl PathBudget {
        pub const DEFAULT: Self = Self {
            max_curves_per_band: 24,
            max_total_curves: 256,
            max_projected_area_px: 512.0 * 512.0,
            max_record_texels: 4_096,
            min_store_headroom_texels: 65_536,
        };
    }

    impl Default for PathBudget {
        fn default() -> Self {
            Self::DEFAULT
        }
    }

    impl Hash for PathBudget {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.max_curves_per_band.hash(state);
            self.max_total_curves.hash(state);
            hash_bits(self.max_projected_area_px).hash(state);
            self.max_record_texels.hash(state);
            self.min_store_headroom_texels.hash(state);
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    pub struct DiagramPathSpec {
        commands: Vec<PathCommand>,
        bounds: Option<[f32; 4]>,
    }

    impl DiagramPathSpec {
        pub fn new(commands: Vec<PathCommand>) -> Self {
            let mut finite = true;
            let mut bounds: Option<[f32; 4]> = None;
            for &cmd in &commands {
                if !cmd.is_finite() {
                    finite = false;
                    continue;
                }
                cmd.visit_points(|p| {
                    bounds = Some(match bounds {
                        Some([x0, y0, x1, y1]) => {
                            [x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1])]
                        }
                        None => [p[0], p[1], p[0], p[1]],
                    });
                });
            }
            Self {
                commands,
                bounds: if finite { bounds } else { None },
            }
        }

        pub fn polygon(points: &[[f32; 2]]) -> Self {
            let Some((&first, rest)) = points.split_first() else {
                return Self::new(Vec::new());
            };
            let mut cmds = Vec::with_capacity(points.len() + 1);
            cmds.push(PathCommand::MoveTo(first));
            cmds.extend(rest.iter().copied().map(PathCommand::LineTo));
            cmds.push(PathCommand::Close);
            Self::new(cmds)
        }

        pub fn rounded_rect(rect: [f32; 4], radius: f32) -> Self {
            let [x, y, w, h] = rect;
            if !(x.is_finite()
                && y.is_finite()
                && w.is_finite()
                && h.is_finite()
                && radius.is_finite())
            {
                return Self::new(vec![PathCommand::MoveTo([f32::NAN, f32::NAN])]);
            }
            if w <= 0.0 || h <= 0.0 {
                return Self::new(Vec::new());
            }
            let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
            let (x1, y1) = (x + w, y + h);
            if r < 1.0e-3 {
                return Self::polygon(&[[x, y], [x1, y], [x1, y1], [x, y1]]);
            }
            let k = r * KAPPA;
            let (has_h, has_v) = ((w - 2.0 * r) > 1.0e-4, (h - 2.0 * r) > 1.0e-4);
            let mut cmds = Vec::with_capacity(10);
            cmds.push(PathCommand::MoveTo([x + r, y]));
            if has_h {
                cmds.push(PathCommand::LineTo([x1 - r, y]));
            }
            cmds.push(PathCommand::CubicTo(
                [x1 - r + k, y],
                [x1, y + r - k],
                [x1, y + r],
            ));
            if has_v {
                cmds.push(PathCommand::LineTo([x1, y1 - r]));
            }
            cmds.push(PathCommand::CubicTo(
                [x1, y1 - r + k],
                [x1 - r + k, y1],
                [x1 - r, y1],
            ));
            if has_h {
                cmds.push(PathCommand::LineTo([x + r, y1]));
            }
            cmds.push(PathCommand::CubicTo(
                [x + r - k, y1],
                [x, y1 - r + k],
                [x, y1 - r],
            ));
            if has_v {
                cmds.push(PathCommand::LineTo([x, y + r]));
            }
            cmds.push(PathCommand::CubicTo(
                [x, y + r - k],
                [x + r - k, y],
                [x + r, y],
            ));
            cmds.push(PathCommand::Close);
            Self::new(cmds)
        }

        pub fn ellipse(center: [f32; 2], rx: f32, ry: f32) -> Self {
            let [cx, cy] = center;
            if !(cx.is_finite() && cy.is_finite() && rx.is_finite() && ry.is_finite()) {
                return Self::new(vec![PathCommand::MoveTo([f32::NAN, f32::NAN])]);
            }
            if rx <= 0.0 || ry <= 0.0 {
                return Self::new(Vec::new());
            }
            let (kx, ky) = (rx * KAPPA, ry * KAPPA);
            Self::new(vec![
                PathCommand::MoveTo([cx, cy - ry]),
                PathCommand::CubicTo([cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy]),
                PathCommand::CubicTo([cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry]),
                PathCommand::CubicTo([cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy]),
                PathCommand::CubicTo([cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry]),
                PathCommand::Close,
            ])
        }

        #[inline]
        pub fn commands(&self) -> &[PathCommand] {
            &self.commands
        }

        #[inline]
        pub fn bounds(&self) -> Option<[f32; 4]> {
            self.bounds
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    pub enum Op {
        Stroke {
            points: Vec<[f32; 2]>,
            closed: bool,
            width: f32,
            cap: LineCap,
            color: Color,
        },
        Fill {
            points: Vec<[f32; 2]>,
            color: Color,
            anti_alias: bool,
        },
        FillDiagram {
            spec: DiagramPathSpec,
            offset: [f32; 2],
            color: Color,
            budget: Option<Box<PathBudget>>,
        },
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Shape {
        pub ops: Vec<Op>,
        pub view_box: Option<[f32; 2]>,
    }

    impl Shape {
        pub fn new() -> Shape {
            Shape::default()
        }

        pub fn fill(mut self, points: impl Into<Vec<[f32; 2]>>, color: Color) -> Shape {
            let points = points.into();
            if points.len() >= 3 {
                self.ops.push(Op::Fill {
                    points,
                    color,
                    anti_alias: true,
                });
            }
            self
        }

        pub fn fill_crisp(mut self, points: impl Into<Vec<[f32; 2]>>, color: Color) -> Shape {
            let points = points.into();
            if points.len() >= 3 {
                self.ops.push(Op::Fill {
                    points,
                    color,
                    anti_alias: false,
                });
            }
            self
        }

        pub fn stroke_with(
            mut self,
            points: impl Into<Vec<[f32; 2]>>,
            closed: bool,
            width: f32,
            cap: LineCap,
            color: Color,
        ) -> Shape {
            let points = points.into();
            if points.len() >= 2 && width > 0.0 {
                self.ops.push(Op::Stroke {
                    points,
                    closed,
                    width,
                    cap,
                    color,
                });
            }
            self
        }

        pub fn fill_diagram_path_at(
            mut self,
            spec: DiagramPathSpec,
            offset: [f32; 2],
            color: Color,
            budget: PathBudget,
        ) -> Shape {
            if !spec.commands().is_empty() {
                let boxed = (budget != PathBudget::DEFAULT).then(|| Box::new(budget));
                self.ops.push(Op::FillDiagram {
                    spec,
                    offset,
                    color,
                    budget: boxed,
                });
            }
            self
        }

        pub fn view_box(mut self, width: f32, height: f32) -> Shape {
            self.view_box = (width > 0.0 && height > 0.0).then_some([width, height]);
            self
        }
    }
}

pub use shape::Shape;

pub mod text {
    use super::{Range, Span, TextStyle};

    const INITIAL_LINE_CAP: usize = 64;
    const MAX_MEASURED_LINES: usize = 4_096;

    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        fn measure_text(
            text_ptr: u32,
            text_len: u32,
            spans_ptr: u32,
            spans_count: u32,
            style_ptr: u32,
        ) -> u64;

        #[link_name = "measure_lines"]
        fn raw_measure_lines(
            text_ptr: u32,
            text_len: u32,
            style_ptr: u32,
            out_ptr: u32,
            out_cap: u32,
        ) -> u32;
    }

    #[inline]
    fn pack_style(style: TextStyle, max_width: Option<f32>) -> [u32; 6] {
        let line_height = if style.line_height.is_finite() {
            style.line_height.max(0.0)
        } else {
            0.0
        };
        [
            style.size.to_bits(),
            style.weight.to_bits(),
            line_height.to_bits(),
            u32::from(style.italic),
            u32::from(max_width.is_some()),
            max_width.unwrap_or(0.0).to_bits(),
        ]
    }

    pub fn measure(
        text: &str,
        spans: &[Span],
        style: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, 0.0);
        }
        let style_block = pack_style(style, max_width);
        let mut packed_spans: Vec<u32> = Vec::new();
        let (spans_ptr, spans_count) = if spans.is_empty() {
            (0u32, 0u32)
        } else {
            packed_spans.reserve(spans.len() * 3);
            for s in spans {
                packed_spans.push(s.start as u32);
                packed_spans.push(s.end as u32);
                packed_spans.push(s.size.unwrap_or(style.size).to_bits());
            }
            (packed_spans.as_ptr().addr() as u32, spans.len() as u32)
        };
        // SAFETY: `text`, `packed_spans` (when non-empty), and `style_block` point to valid
        // immutable guest memory for the duration of the synchronous host import call.
        let packed = unsafe {
            measure_text(
                text.as_ptr().addr() as u32,
                text.len() as u32,
                spans_ptr,
                spans_count,
                style_block.as_ptr().addr() as u32,
            )
        };
        let w = f32::from_bits(packed as u32);
        let h = f32::from_bits((packed >> 32) as u32);
        (
            if w.is_finite() { w } else { 0.0 },
            if h.is_finite() { h } else { 0.0 },
        )
    }

    pub fn measure_lines(
        text: &str,
        style: TextStyle,
        max_width: Option<f32>,
    ) -> Vec<(Range<usize>, f32)> {
        if text.is_empty() {
            return Vec::new();
        }
        let style_block = pack_style(style, max_width);
        let mut cap = INITIAL_LINE_CAP;
        let mut buf = vec![0u32; cap * 3];
        // SAFETY: `text`, `style_block`, and `buf` point to valid guest memory for the duration
        // of the synchronous host import call, and the host writes at most `cap` 12-byte entries.
        let mut total = unsafe {
            raw_measure_lines(
                text.as_ptr().addr() as u32,
                text.len() as u32,
                style_block.as_ptr().addr() as u32,
                buf.as_mut_ptr().addr() as u32,
                cap as u32,
            )
        } as usize;
        let capped = total.min(MAX_MEASURED_LINES);
        if capped > cap {
            cap = capped;
            buf.resize(cap * 3, 0);
            // SAFETY: `buf` now holds `cap * 3` `u32` words for the retry call.
            total = unsafe {
                raw_measure_lines(
                    text.as_ptr().addr() as u32,
                    text.len() as u32,
                    style_block.as_ptr().addr() as u32,
                    buf.as_mut_ptr().addr() as u32,
                    cap as u32,
                )
            } as usize;
        }
        let count = total.min(cap);
        let mut out = Vec::with_capacity(count);
        for chunk in buf[..count * 3].chunks_exact(3) {
            let start = chunk[0] as usize;
            let end = chunk[1] as usize;
            let baseline = f32::from_bits(chunk[2]);
            if start <= end
                && end <= text.len()
                && text.is_char_boundary(start)
                && text.is_char_boundary(end)
                && baseline.is_finite()
            {
                out.push((start..end, baseline));
            }
        }
        out
    }
}
