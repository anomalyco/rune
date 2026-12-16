//! Vector and flat caption-button glyph geometry helpers.

#![forbid(unsafe_code)]

use crate::el::el;
#[cfg(any(
    not(any(
        all(
            any(
                target_os = "windows",
                all(
                    unix,
                    not(target_vendor = "apple"),
                    not(target_os = "android"),
                    not(target_family = "wasm"),
                ),
            ),
            feature = "desktop-shell",
        ),
        feature = "headless"
    )),
    feature = "test-support",
    test,
))]
use crate::el::{row, text};
use crate::{Color, El};
#[cfg(any(
    all(
        any(
            target_os = "windows",
            all(
                unix,
                not(target_vendor = "apple"),
                not(target_os = "android"),
                not(target_family = "wasm"),
            ),
        ),
        feature = "desktop-shell",
    ),
    feature = "headless",
    test
))]
use crate::{LineCap, Shape};

use super::super::CaptionButton;

/// Multiplication-sign (`×`) size ratio relative to the `10 pt` symbol box and weight for flat
/// lean-build close buttons.
#[cfg(any(
    not(any(
        all(
            any(
                target_os = "windows",
                all(
                    unix,
                    not(target_vendor = "apple"),
                    not(target_os = "android"),
                    not(target_family = "wasm"),
                ),
            ),
            feature = "desktop-shell",
        ),
        feature = "headless"
    )),
    feature = "test-support",
    test,
))]
const CLOSE_GLYPH_SCALE: f32 = 1.4;
#[cfg(any(
    not(any(
        all(
            any(
                target_os = "windows",
                all(
                    unix,
                    not(target_vendor = "apple"),
                    not(target_os = "android"),
                    not(target_family = "wasm"),
                ),
            ),
            feature = "desktop-shell",
        ),
        feature = "headless"
    )),
    feature = "test-support",
    test,
))]
const CLOSE_GLYPH_WEIGHT: f32 = 400.0;

/// Pure decision predicate mirroring the compile-time `#[cfg(...)]` gate in [`symbol_el`]: returns
/// `true` when caption buttons emit vector `Shape` glyphs rather than flat `el()` / `text()`
/// primitives.
#[inline]
pub const fn uses_vector_symbols(
    is_win_or_unix_desktop: bool,
    desktop_shell: bool,
    headless: bool,
    is_test: bool,
) -> bool {
    (is_win_or_unix_desktop && desktop_shell) || headless || is_test
}

/// The symbol, laid out in device pixels so its strokes land on whole pixels: `scale` is device
/// pixels per view point, `window` per window point, which sizes the glyph.
///
/// Lean builds outside Windows or non-Apple/Android/Wasm Unix desktop targets with `desktop-shell`,
/// `headless`, and tests emit flat `el()` / `text()` primitives via `symbol_el_flat` so
/// `titlebar::frame` never constructs a `Shape` (keeping `USED_VECTOR` unlatched so LTO can strip
/// `VectorHooks`).
pub fn symbol_el(
    button: CaptionButton,
    maximized: bool,
    ink: Color,
    (w, h): (f32, f32),
    (scale, window): (f32, f32),
) -> El {
    #[cfg(any(
        all(
            any(
                target_os = "windows",
                all(
                    unix,
                    not(target_vendor = "apple"),
                    not(target_os = "android"),
                    not(target_family = "wasm"),
                ),
            ),
            feature = "desktop-shell",
        ),
        feature = "headless",
        test
    ))]
    {
        let g = (10.0 * window).round();
        let s = window.round().max(1.0);
        let (bw, bh) = ((w * scale).round(), (h * scale).round());
        let (x, y) = (((bw - g) / 2.0).floor(), ((bh - g) / 2.0).floor());
        let pt = 1.0 / scale;
        let shape = match button {
            CaptionButton::Minimize => {
                let top = (g / 2.0).floor();
                Shape::new().fill(quad(0.0, top, g, s, pt), ink)
            }
            CaptionButton::Maximize if maximized => restore(g, s, (scale, window), ink),
            CaptionButton::Maximize => {
                let r = (1.5 * window).floor();
                Shape::new().stroke_with(
                    rounded([s / 2.0, s / 2.0, g - s / 2.0, g - s / 2.0], [r; 4], pt),
                    true,
                    s * pt,
                    LineCap::Round,
                    ink,
                )
            }
            CaptionButton::Close => {
                let scaled = |p: [f32; 2]| [p[0] * pt, p[1] * pt];
                Shape::new()
                    .line(
                        scaled([0.0, 0.0]),
                        scaled([g, g]),
                        s * pt * 1.05,
                        LineCap::Butt,
                        ink,
                    )
                    .line(
                        scaled([g, 0.0]),
                        scaled([0.0, g]),
                        s * pt * 1.05,
                        LineCap::Butt,
                        ink,
                    )
            }
        };
        el().absolute(x * pt, y * pt)
            .size(g * pt, g * pt)
            .shape(shape)
            .a11y_hidden()
    }
    #[cfg(not(any(
        all(
            any(
                target_os = "windows",
                all(
                    unix,
                    not(target_vendor = "apple"),
                    not(target_os = "android"),
                    not(target_family = "wasm"),
                ),
            ),
            feature = "desktop-shell",
        ),
        feature = "headless",
        test
    )))]
    {
        symbol_el_flat(button, maximized, ink, (w, h), (scale, window))
    }
}

/// Flat `el()` / `text()` caption symbol with the same `g × g` device-pixel box as [`symbol_el`],
/// staying on upright rectangles and a centered `×` glyph with zero `Shape`, `.rotate()`, or
/// opacity modifiers so `USED_VECTOR` and `LAYER_EFFECTS_HOOK` remain unregistered.
#[cfg(any(
    not(any(
        all(
            any(
                target_os = "windows",
                all(
                    unix,
                    not(target_vendor = "apple"),
                    not(target_os = "android"),
                    not(target_family = "wasm"),
                ),
            ),
            feature = "desktop-shell",
        ),
        feature = "headless"
    )),
    feature = "test-support",
    test,
))]
pub fn symbol_el_flat(
    button: CaptionButton,
    maximized: bool,
    ink: Color,
    (w, h): (f32, f32),
    (scale, window): (f32, f32),
) -> El {
    let g = (10.0 * window).round();
    let s = window.round().max(1.0);
    let (bw, bh) = ((w * scale).round(), (h * scale).round());
    let (x, y) = (((bw - g) / 2.0).floor(), ((bh - g) / 2.0).floor());
    let pt = 1.0 / scale;
    let container = el()
        .absolute(x * pt, y * pt)
        .size(g * pt, g * pt)
        .a11y_hidden();
    match button {
        CaptionButton::Minimize => {
            let top = (g / 2.0).floor();
            container.child(el().absolute(0.0, top * pt).size(g * pt, s * pt).fill(ink))
        }
        CaptionButton::Maximize if maximized => {
            let sep = (2.0 * window).round().max(s);
            let front_sz = (g - sep).max(s);
            let top_w = (front_sz - s).max(0.0);
            let r = (1.5 * window).floor();
            let front = el()
                .absolute(0.0, sep * pt)
                .size(front_sz * pt, front_sz * pt)
                .border(s * pt, ink)
                .radius(r * pt);
            let back_top = (top_w > 0.0).then(|| {
                el().absolute(sep * pt, 0.0)
                    .size(top_w * pt, s * pt)
                    .fill(ink)
            });
            let back_right = el()
                .absolute((g - s) * pt, 0.0)
                .size(s * pt, front_sz * pt)
                .fill(ink);
            container.child(front).children(back_top).child(back_right)
        }
        CaptionButton::Maximize => {
            let r = (1.5 * window).floor();
            container.border(s * pt, ink).radius(r * pt)
        }
        CaptionButton::Close => {
            let glyph = text("\u{00D7}")
                .font(crate::TextStyle::new(
                    g * CLOSE_GLYPH_SCALE * pt,
                    CLOSE_GLYPH_WEIGHT,
                ))
                .color(ink)
                .a11y_hidden();
            container.child(
                row()
                    .absolute(-g * 0.5 * pt, -g * 0.5 * pt)
                    .size(g * 2.0 * pt, g * 2.0 * pt)
                    .center()
                    .a11y_hidden()
                    .child(glyph),
            )
        }
    }
}

/// Two rounded squares: the front one at the bottom left, and the top and right edges of the
/// one behind it.
#[cfg(any(
    all(
        any(
            target_os = "windows",
            all(
                unix,
                not(target_vendor = "apple"),
                not(target_os = "android"),
                not(target_family = "wasm"),
            ),
        ),
        feature = "desktop-shell",
    ),
    feature = "headless",
    test
))]
fn restore(g: f32, s: f32, (scale, window): (f32, f32), ink: Color) -> Shape {
    let pt = 1.0 / scale;
    let sep = 2.0 * window;
    let r = (1.5 * window).floor();
    let half = s / 2.0;
    let front = [half, sep + half, g - sep - half, g - half];
    let behind = [
        front[0] + sep,
        front[1] - sep,
        front[2] + sep,
        front[3] - sep,
    ];
    // Only the part of the square behind that clears the front one: from its top-left corner
    // over the top and down the right side, stopping above the front square's top.
    let mut back = rounded(behind, [r, 2.0 * r, r, r], pt);
    let clear = |p: &[f32; 2]| p[1] < (front[1] - half) * pt || p[0] > (front[2] + half) * pt;
    back.retain(clear);
    Shape::new()
        .stroke_with(
            rounded(front, [r; 4], pt),
            true,
            s * pt,
            LineCap::Round,
            ink,
        )
        .stroke_with(back, false, s * pt, LineCap::Round, ink)
}

/// A filled rectangle at pixel coordinates, as points.
#[cfg(any(
    all(
        any(
            target_os = "windows",
            all(
                unix,
                not(target_vendor = "apple"),
                not(target_os = "android"),
                not(target_family = "wasm"),
            ),
        ),
        feature = "desktop-shell",
    ),
    feature = "headless",
    test
))]
fn quad(x: f32, y: f32, w: f32, h: f32, pt: f32) -> Vec<[f32; 2]> {
    vec![
        [x * pt, y * pt],
        [(x + w) * pt, y * pt],
        [(x + w) * pt, (y + h) * pt],
        [x * pt, (y + h) * pt],
    ]
}

/// The outline of the rectangle `[left, top, right, bottom]` (pixels) with corner radii
/// `[top-left, top-right, bottom-right, bottom-left]`, clockwise from the top-left corner's
/// start, as points.
#[cfg(any(
    all(
        any(
            target_os = "windows",
            all(
                unix,
                not(target_vendor = "apple"),
                not(target_os = "android"),
                not(target_family = "wasm"),
            ),
        ),
        feature = "desktop-shell",
    ),
    feature = "headless",
    test
))]
fn rounded([l, t, r, b]: [f32; 4], radii: [f32; 4], pt: f32) -> Vec<[f32; 2]> {
    let corners = [
        ([l, t], radii[0], 180.0),
        ([r, t], radii[1], 270.0),
        ([r, b], radii[2], 0.0),
        ([l, b], radii[3], 90.0),
    ];
    let cap: usize = corners
        .iter()
        .map(|&(_, radius, _)| if radius > 0.0 { 5 } else { 1 })
        .sum();
    let mut out = Vec::with_capacity(cap);
    for &([x, y], radius, start) in &corners {
        let (dx, dy) = match start as i32 {
            180 => (1.0, 1.0),
            270 => (-1.0, 1.0),
            0 => (-1.0, -1.0),
            _ => (1.0, -1.0),
        };
        let centre = [x + dx * radius, y + dy * radius];
        let steps = if radius > 0.0 { 4 } else { 0 };
        for i in 0..=steps {
            let a = (start + 90.0 * i as f32 / steps.max(1) as f32).to_radians();
            let (sin, cos) = a.sin_cos();
            out.push([
                (centre[0] + radius * cos) * pt,
                (centre[1] + radius * sin) * pt,
            ]);
        }
    }
    out
}
