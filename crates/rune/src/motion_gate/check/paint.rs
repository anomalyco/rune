//! What an element paints on one frame, beside its rect and opacity: its colours, corners,
//! blurs, shadow, effect payload, image and place in the paint order, and how far apart two
//! frames of it look.

use crate::color::{Color, over};

pub use rune_el::runtime_pods::motion_gate::{
    C_BORDER, C_FILL, C_GRADIENT, C_OUTLINE, C_SHADOW, C_TEXT, COLORS, GlyphProbe, Paint,
    S_BACKDROP, S_BLUR, S_BORDER, S_RADIUS, S_SHADOW, SIZES, at_once,
};

/// OKLab with its lightness through Ottosson's toe (`L_r`), which follows CIELAB's near black:
/// plain OKLab's cube root makes the last percent of a fade to black look like a big step.
pub fn toe([l, a, b]: [f32; 3]) -> [f32; 3] {
    const K1: f32 = 0.206;
    const K2: f32 = 0.03;
    const K3: f32 = (1.0 + K1) / (1.0 + K2);
    let x = K3 * l - K1;
    let lr = 0.5 * (x + (x * x + 4.0 * K2 * K3 * l).max(0.0).sqrt());
    let s = if l > 1e-4 { lr / l } else { 0.0 };
    [lr, a * s, b * s]
}

fn seen(c: Color) -> [f32; 3] {
    let [l, a, b, _] = c.to_oklab();
    toe([l, a, b])
}

/// Perceptual distance between two colours as they'd show on black and on white, whichever is
/// larger, in OKLab (0 is the same, 1 is black to white). An alpha change counts as far as it
/// shows.
pub fn oklab_de(a: Color, b: Color) -> f32 {
    let on = |c: Color, bg: Color| -> [f32; 3] {
        let [r, g, b, al] = over(c.premul(1.0), bg.premul(1.0));
        seen(Color { r, g, b, a: al })
    };
    [Color::BLACK, Color::WHITE]
        .into_iter()
        .map(|bg| {
            let (x, y) = (on(a, bg), on(b, bg));
            let (dl, da, db) = (x[0] - y[0], x[1] - y[1], x[2] - y[2]);
            dl * dl + da * da + db * db
        })
        .fold(0.0, f32::max)
        .sqrt()
}

/// How much a change over `area` pt² counts against a 40×40 control: a large surface's
/// change shows more, a speck's less, and one under 16 pt² not at all.
pub fn area_weight(area: f32) -> f32 {
    if area < 16.0 { 0.0 } else { (area / 1600.0).powf(0.25).clamp(0.5, 2.5) }
}

/// One painted property the checks follow: where a frame's value sits, so that how far apart
/// two frames' points are is how different they look, and how much of it shows.
pub struct Channel {
    pub name: &'static str,
    /// Its value as a point, scaled so a distance of 1 is a change a person sees at once on a
    /// 40×40 control.
    pub embed: fn(&Paint) -> V,
    /// How much a change counts for, given the visible part `rect` (see [`area_weight`]).
    pub weight: fn(&Paint, &[f32; 4]) -> f32,
}

pub type V = [f32; 6];

fn ring(r: &[f32; 4], width: f32) -> f32 {
    (2.0 * (r[2] + r[3]) * width.max(0.0)).min(r[2] * r[3])
}

/// A colour as it shows on black and on white, in OKLab, scaled so ΔE 0.08 is 1.
fn lab(c: Color) -> V {
    let on = |bg: Color| {
        let [r, g, b, al] = over(c.premul(1.0), bg.premul(1.0));
        seen(Color { r, g, b, a: al })
    };
    let (k, w) = (on(Color::BLACK), on(Color::WHITE));
    [k[0], k[1], k[2], w[0], w[1], w[2]].map(|v| v / (0.08 * std::f32::consts::SQRT_2))
}

fn size(v: f32, unit: f32) -> V {
    [v / unit, 0.0, 0.0, 0.0, 0.0, 0.0]
}

/// A point for each distinct value of a hash, all √2 apart: a swap is a step of 1.4 and a swap
/// back returns where it was.
fn token(h: u64) -> V {
    let mut x = h ^ 0x9E37_79B9_7F4A_7C15;
    std::array::from_fn(|_| {
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 29;
        (x >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    }).map(|v: f32| v / 1.41)
}

fn area(r: &[f32; 4]) -> f32 {
    r[2].max(0.0) * r[3].max(0.0)
}

/// Every channel the element checks follow.
pub const CHANNELS: &[Channel] = &[
    Channel { name: "fill", embed: |p| lab(p.colors[C_FILL]), weight: |_, r| area_weight(area(r)) },
    Channel { name: "border", embed: |p| lab(p.colors[C_BORDER]), weight: |p, r| area_weight(ring(r, p.sizes[S_BORDER].max(1.0)) * 6.0) },
    Channel { name: "text-color", embed: |p| lab(p.colors[C_TEXT]), weight: |_, r| area_weight(0.4 * area(r)) },
    Channel { name: "shadow", embed: |p| lab(p.colors[C_SHADOW]), weight: |_, r| area_weight(0.5 * area(r)) },
    Channel { name: "gradient", embed: |p| {
        let (a, b) = (lab(p.colors[C_GRADIENT]), lab(p.gradient_end));
        std::array::from_fn(|i| (a[i] + b[i]) / 2.0)
    }, weight: |_, r| area_weight(area(r)) },
    Channel { name: "outline", embed: |p| lab(p.colors[C_OUTLINE]), weight: |_, r| area_weight(ring(r, 2.0) * 6.0) },
    Channel { name: "radius", embed: |p| [p.corners[0] / 3.0, p.corners[1] / 3.0, p.corners[2] / 3.0, p.corners[3] / 3.0, 0.0, 0.0], weight: |p, r| if p.shows_corners() && area(r) >= 16.0 { 1.0 } else { 0.0 } },
    Channel { name: "border-width", embed: |p| size(p.sizes[S_BORDER], 1.0), weight: |p, _| if p.colors[C_BORDER].a > 0.05 { 1.0 } else { 0.0 } },
    Channel { name: "blur", embed: |p| size(p.sizes[S_BLUR], 2.0), weight: |_, _| 1.0 },
    Channel { name: "backdrop-blur", embed: |p| size(p.sizes[S_BACKDROP], 4.0), weight: |_, _| 1.0 },
    Channel { name: "shadow-blur", embed: |p| size(p.sizes[S_SHADOW], 4.0), weight: |p, _| if p.colors[C_SHADOW].a > 0.05 { 1.0 } else { 0.0 } },
    Channel { name: "effect", embed: |p| match p.effect {
        Some(d) => [d[0], d[1], d[2], d[3], 0.0, 1.0].map(|v| v / 0.5),
        None => [0.0; 6],
    }, weight: |_, r| if area(r) >= 16.0 { 1.0 } else { 0.0 } },
    Channel { name: "image", embed: |p| p.image.map_or([0.0; 6], |(id, g)| token(id.wrapping_mul(31).wrapping_add(g))), weight: |_, r| if area(r) >= 16.0 { 1.0 } else { 0.0 } },
];

// `rune_el::runtime_pods::motion_gate::at_once` encodes fixed bit indices against `CHANNELS`
// (`0: fill`, `1: border`, `3: shadow`, `4: gradient`, `5: outline`, `6: radius`, `8: blur`,
// `10: shadow-blur`).
const _: () = assert!(CHANNELS.len() == 13);

/// The colour a channel shows, for evidence: its swatch.
pub fn swatch(p: &Paint, channel: &str) -> Option<Color> {
    Some(match channel {
        "fill" => p.colors[C_FILL],
        "border" => p.colors[C_BORDER],
        "text-color" => p.colors[C_TEXT],
        "shadow" => p.colors[C_SHADOW],
        "gradient" => p.colors[C_GRADIENT],
        "outline" => p.colors[C_OUTLINE],
        _ => return None,
    })
}

/// A channel's value as text, for evidence.
pub fn value(p: &Paint, channel: &str) -> String {
    if let Some(c) = swatch(p, channel) { return c.hex(); }
    match channel {
        "radius" => {
            let c = p.corners;
            if (c[0] - c[1]).abs() < 0.05 && (c[0] - c[2]).abs() < 0.05 && (c[0] - c[3]).abs() < 0.05 {
                format!("{:.1}", c[0])
            } else {
                format!("[{:.1} {:.1} {:.1} {:.1}]", c[0], c[1], c[2], c[3])
            }
        },
        "border-width" => format!("{:.1}", p.sizes[S_BORDER]),
        "blur" => format!("{:.1}", p.sizes[S_BLUR]),
        "backdrop-blur" => format!("{:.1}", p.sizes[S_BACKDROP]),
        "shadow-blur" => format!("{:.1}", p.sizes[S_SHADOW]),
        "effect" => p.effect.map_or_else(|| "none".into(), |d| format!("[{:.2} {:.2} {:.2} {:.2}]", d[0], d[1], d[2], d[3])),
        "image" => p.image.map_or_else(|| "none".into(), |(id, g)| format!("#{id}.{g}")),
        "z-order" => p.rank.to_string(),
        _ => String::new(),
    }
}
