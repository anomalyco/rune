//! Pure-Rust `window.open` feature-string formatting, placement resolution, and key validation
//! for shared-state browser popup windows (`Tx::open_shared_window` on `wasm32`).

use std::fmt::Write as _;

/// Prefix separating popup window keys from same-page `<canvas id="…">` keys in `IslandRegistry`.
pub(crate) const POPUP_REGISTRY_PREFIX: &str = "__rune_popup__:";

/// Minimum CSS-pixel popup dimension (matches the 100 px floor enforced by desktop browsers).
pub(crate) const MIN_POPUP_DIM: u32 = 100;

/// Upper bound on CSS-pixel popup dimensions passed to `window.open`.
const MAX_POPUP_DIM: u32 = 16_384;

/// Default fallback logical size when a caller supplies non-finite or non-positive dimensions.
const DEFAULT_POPUP_SIZE: (u32, u32) = (640, 480);

/// Resolved CSS-pixel geometry and flags for a `window.open` popup window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PopupGeometry {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) left: Option<i32>,
    pub(crate) top: Option<i32>,
    pub(crate) resizable: bool,
}

fn sanitize_dim(raw: f32, fallback: u32) -> u32 {
    if !raw.is_finite() || raw <= 0.0 {
        return fallback;
    }
    (raw.round() as u32).clamp(MIN_POPUP_DIM, MAX_POPUP_DIM)
}

fn sanitize_coord(raw: f64) -> Option<i32> {
    if !raw.is_finite() {
        return None;
    }
    Some(raw.round().clamp(-32_768.0, 32_768.0) as i32)
}

/// Resolves a popup's CSS-pixel size and optional screen position from the spec's logical `size`,
/// explicit `position`, `centered` flag, and optional opener screen work area
/// `(avail_left, avail_top, avail_width, avail_height)`.
pub(crate) fn resolve_popup_geometry(
    size: (f32, f32),
    position: Option<(f64, f64)>,
    centered: bool,
    resizable: bool,
    screen_avail: Option<(f64, f64, f64, f64)>,
) -> PopupGeometry {
    let width = sanitize_dim(size.0, DEFAULT_POPUP_SIZE.0);
    let height = sanitize_dim(size.1, DEFAULT_POPUP_SIZE.1);
    let (left, top) = if let Some((x, y)) = position {
        match (sanitize_coord(x), sanitize_coord(y)) {
            (Some(lx), Some(ly)) => (Some(lx), Some(ly)),
            _ => (None, None),
        }
    } else if centered && let Some((al, at, aw, ah)) = screen_avail {
        let cx = al + ((aw - f64::from(width)) * 0.5).max(0.0);
        let cy = at + ((ah - f64::from(height)) * 0.5).max(0.0);
        (sanitize_coord(cx), sanitize_coord(cy))
    } else {
        (None, None)
    };
    PopupGeometry { width, height, left, top, resizable }
}

/// Formats the `windowFeatures` argument for `window.open('', '_blank', features)`.
///
/// Always includes `popup=yes` so browsers open a separate window instead of a tab, and never
/// includes `noopener` because Rune needs the returned same-origin `Window` to mount the canvas.
pub(crate) fn format_popup_features(geom: &PopupGeometry) -> String {
    let mut out = String::with_capacity(96);
    write!(out, "popup=yes,width={},height={}", geom.width, geom.height).ok();
    if let (Some(left), Some(top)) = (geom.left, geom.top) {
        write!(out, ",left={left},top={top}").ok();
    }
    let res = if geom.resizable { "yes" } else { "no" };
    write!(out, ",resizable={res},scrollbars=no").ok();
    out
}

/// Returns the isolated `IslandRegistry` key for a popup window keyed `key`.
pub(crate) fn popup_registry_key(key: &str) -> String {
    let mut out = String::with_capacity(POPUP_REGISTRY_PREFIX.len() + key.len());
    out.push_str(POPUP_REGISTRY_PREFIX);
    out.push_str(key);
    out
}

/// Validates a shared-window key against empty strings, the primary window's key, and currently
/// open popup window keys.
pub(crate) fn validate_shared_window_key<'a>(
    key: &str,
    primary_key: Option<&str>,
    mut open_keys: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("shared window key must not be empty".to_owned());
    }
    if primary_key == Some(key) || open_keys.any(|existing| existing == key) {
        return Err(format!("shared window key {key:?} is already open"));
    }
    Ok(())
}

/// Converts browser popup bounds `[screen_x, screen_y, inner_w, inner_h, outer_w, outer_h]` in
/// CSS pixels into a [`crate::WindowPlacement`] and logical outer size.
pub(crate) fn placement_from_popup_bounds(
    bounds: [f64; 6],
    scale: f64,
    work_area: Option<(f64, f64, f64, f64)>,
) -> (crate::WindowPlacement, (f32, f32)) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let [sx, sy, iw, ih, ow, oh] = bounds;
    let pos = ((sx * scale).round() as i32, (sy * scale).round() as i32);
    let chrome_x = ((ow - iw).max(0.0) * 0.5 * scale).round() as i32;
    let chrome_y = ((oh - ih).max(0.0) * scale).round() as i32;
    let content_size = (
        (iw.max(0.0) * scale).round() as u32,
        (ih.max(0.0) * scale).round() as u32,
    );
    let work_area = work_area.map(|(al, at, aw, ah)| {
        (
            ((al * scale).round() as i32, (at * scale).round() as i32),
            ((aw.max(0.0) * scale).round() as u32, (ah.max(0.0) * scale).round() as u32),
        )
    });
    let placement = crate::WindowPlacement {
        position: pos,
        content_position: (pos.0.saturating_add(chrome_x), pos.1.saturating_add(chrome_y)),
        content_size,
        scale,
        maximized: false,
        minimized: false,
        full_screen: false,
        restore: None,
        display: None,
        work_area,
    };
    (placement, (ow.max(0.0) as f32, oh.max(0.0) as f32))
}

#[cfg(test)]
#[path = "popup_tests.rs"]
mod tests;
