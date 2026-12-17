//! X11 `WM_NORMAL_HINTS` aspect-ratio constraint (`PAspect` `min_aspect` / `max_aspect`).
//!
//! Ratio-to-integer encoding lives in a pure cross-platform helper tested on every host; only the
//! `x11rb` property read-modify-write runs on Unix X11 targets.

/// Upper bound on encoded X11 `PAspect` numerator/denominator so window managers multiplying
/// `pixel_size * aspect` in 32-bit signed integers never overflow.
const MAX_HINT_COMPONENT: i32 = 10_000;

fn gcd(mut a: i32, mut b: i32) -> i32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

/// Encodes a positive finite aspect ratio `(width, height)` into reduced positive `i32`
/// `(numerator, denominator)` components suitable for X11 `WM_NORMAL_HINTS` `PAspect`.
///
/// Exact integer and 1-2 decimal ratios (such as `(16.0, 9.0)` and `(9.0, 19.5)`) keep their exact
/// reduced fraction (`(16, 9)`, `(6, 13)`); arbitrary ratios scale cleanly within `1..=10_000`.
pub(crate) fn encode_x11_aspect_ratio(ratio: (f32, f32)) -> Option<(i32, i32)> {
    let (w, h) = (f64::from(ratio.0), f64::from(ratio.1));
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }

    for mult in [1.0_f64, 10.0, 100.0] {
        let sw = w * mult;
        let sh = h * mult;
        let rw = sw.round();
        let rh = sh.round();
        if (sw - rw).abs() <= 1e-4 && (sh - rh).abs() <= 1e-4 && rw >= 1.0 && rh >= 1.0 {
            let max_v = rw.max(rh);
            if max_v <= f64::from(MAX_HINT_COMPONENT) {
                let (nw, nh) = (rw as i32, rh as i32);
                let g = gcd(nw, nh);
                return Some((nw / g, nh / g));
            }
        }
    }

    let max_v = w.max(h);
    let scale = f64::from(MAX_HINT_COMPONENT) / max_v;
    let nw = (w * scale).round().clamp(1.0, f64::from(MAX_HINT_COMPONENT)) as i32;
    let nh = (h * scale).round().clamp(1.0, f64::from(MAX_HINT_COMPONENT)) as i32;
    let g = gcd(nw, nh);
    Some((nw / g, nh / g))
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
mod native {
    use winit::platform::x11::WindowExtX11;

    use super::encode_x11_aspect_ratio;

    /// Updates `WM_NORMAL_HINTS` `PAspect` (`min_aspect = max_aspect`) on `rune-window`'s
    /// primary X11 connection and persists it across future `WM_NORMAL_HINTS` rewrites.
    pub(crate) fn set_aspect_ratio(window: &winit::window::Window, ratio: Option<(f32, f32)>) {
        window.set_x11_aspect_ratio(ratio.and_then(encode_x11_aspect_ratio));
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
pub(crate) use native::set_aspect_ratio;

#[cfg(test)]
#[path = "aspect_ratio_tests.rs"]
mod tests;
