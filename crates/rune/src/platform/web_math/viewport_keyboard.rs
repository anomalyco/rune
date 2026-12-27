//! Explicit state machine distinguishing overlay virtual keyboards (`visualViewport` shrinks while
//! `window.innerHeight` stays fixed, e.g. iOS Safari and Chrome Android `resizes-visual`) from
//! layout-resizing virtual keyboards (`window.innerHeight` shrinks with `visualViewport`, e.g.
//! Firefox Android and Chrome Android `interactive-widget=resizes-content`).
//!
//! Kept out of `platform/web/input.rs` (which only builds on `wasm32`) so every browser transition
//! runs in deterministic headless Rust tests.
#![cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]

#[cfg(any(target_arch = "wasm32", test))]
use crate::runtime::RuntimeCore;

/// Sub-pixel / 1 CSS pt noise floor matching `visual_viewport_y` filtering.
const EPS: f32 = 1.0;
/// Visual viewport scale above which `platform.js` includes `scale` for pinch-zoom resolution.
const PINCH_ZOOM_SCALE_THRESHOLD: f32 = 1.01;
/// Minimum layout-height shrink (CSS pt) treated as a `resizes-content` keyboard while a text
/// field has focus on a non-hover (touch) device. Exceeds typical mobile URL bar height (~56–88 pt)
/// while catching compact and landscape soft keyboards.
const MIN_RESIZE_KB_FOCUSED: f32 = 100.0;
/// Minimum layout-height shrink (CSS pt) treated as a `resizes-content` keyboard without active
/// text focus when `100lvh` stayed at/above the baseline (excluding split-screen and DevTools
/// resizes, which shrink `100lvh` too).
const MIN_RESIZE_KB_UNFOCUSED_LVH: f32 = 150.0;
/// Hysteresis threshold (CSS pt) to leave [`WebViewportKeyboard::KeyboardResized`] when the
/// keyboard closes, allowing a ~56–64 pt browser URL bar to remain visible on dismiss.
const RESIZE_KB_CLOSE_THRESHOLD: f32 = 80.0;

/// Single viewport sample reported by the browser shell, in unzoomed CSS window points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WebViewportSample {
    /// Layout viewport width in CSS points.
    pub(crate) layout_w: f32,
    /// Layout viewport height fallback in CSS points (overridden by `visual[2]` when present).
    pub(crate) layout_h: f32,
    /// Browser `100lvh` height in CSS points (`0.0` when unavailable).
    pub(crate) large_h: f32,
    /// Resolved unscaled `window.visualViewport` band `[top, bottom, layout_h]`, or `None` when
    /// embedded, unavailable, or pure pinch-zoom (`height * scale >= layout_h - EPS`).
    pub(crate) visual: Option<[f32; 3]>,
    /// True for inline `App::canvas_id` islands and `App::web_document` page mode.
    pub(crate) embedded: bool,
    /// True when the primary pointer cannot hover (`(hover: none)`).
    pub(crate) hover_none: bool,
    /// True when a Rune editable text field or `El::ime_cursor` owns the web IME proxy.
    pub(crate) text_focused: bool,
}

/// Resolved host geometry produced by [`WebViewportKeyboard::step`], in CSS window points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct WebViewportResolution {
    /// Visible vertical band `(top, bottom)` when occluded or shifted from the layout viewport.
    pub(crate) visual_viewport_y: Option<(f32, f32)>,
    /// Overlay-only bottom keyboard occlusion (`0.0` on `resizes-content` so callers never
    /// double-pad against an already-shrunken `Cx::window_size()`).
    pub(crate) keyboard_inset: f32,
    /// Pre-keyboard layout viewport `(width, height)` while the host shrank `window.innerHeight`
    /// for the keyboard; `None` when `Cx::unoccluded_viewport_size()` matches `Cx::window_size()`.
    pub(crate) unoccluded_size: Option<(f32, f32)>,
    /// Whether the host currently shrank the root layout surface for the software keyboard.
    pub(crate) keyboard_resizes_viewport: bool,
}

/// Summary returned by [`apply_web_viewport`] for deciding whether to request a redraw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebViewportApplied {
    /// True when `keyboard_inset` changed or a read viewport metric changed (view needs a frame).
    pub(crate) needs_frame: bool,
    /// True when an overlay visual band is active.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) has_visual_band: bool,
    /// True when mobile keyboard occlusion grew or a mobile keyboard shrank the viewport while
    /// focused so `caret_follow` was requested for the next frame.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) caret_follow: bool,
}

/// State machine tracking a full-window web canvas's pre-keyboard reference height.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum WebViewportKeyboard {
    /// No full-window viewport sample recorded yet (or embedded/document canvas).
    #[default]
    Unset,
    /// Layout viewport height is the unoccluded reference height.
    Baseline { width: f32, height: f32 },
    /// Holding pre-keyboard `baseline_h` while an animated `resizes-content` keyboard shrinks
    /// through intermediate frames below `MIN_RESIZE_KB_FOCUSED`, tracking `last_h` separately so
    /// repeated identical subthreshold samples never count as additional shrinkage.
    Opening { width: f32, baseline_h: f32, last_h: f32 },
    /// Entered while unfocused solely because `100lvh` stayed pinned; if `100lvh` subsequently
    /// shrinks below `baseline_h - EPS` while still unfocused (e.g. split-screen or DevTools
    /// height shrink whose `100lvh` update trailed `innerHeight`), returns immediately to
    /// [`Self::Baseline`]. Promotes to [`Self::KeyboardResized`] once a text field gains focus.
    KeyboardResizedUnfocused { width: f32, baseline_h: f32, last_h: f32 },
    /// Browser shrank `window.innerHeight` (`resizes-content`) for the software keyboard while
    /// preserving `width`.
    KeyboardResized { width: f32, baseline_h: f32, last_h: f32 },
}

impl WebViewportKeyboard {
    /// Advances the state machine with one viewport sample and returns the resolved geometry.
    pub(crate) fn step(&mut self, sample: WebViewportSample) -> WebViewportResolution {
        let valid_visual = sample.visual.filter(|&[top, bottom, lh]| {
            top.is_finite() && bottom.is_finite() && lh.is_finite() && lh > 0.0 && bottom > top
        });
        let layout_w = sample.layout_w;
        let layout_h = valid_visual.map_or(sample.layout_h, |[_, _, lh]| lh);
        if sample.embedded
            || !layout_w.is_finite()
            || layout_w <= 0.0
            || !layout_h.is_finite()
            || layout_h <= 0.0
        {
            *self = Self::Unset;
            return WebViewportResolution::default();
        }

        let (visual_viewport_y, keyboard_inset) = match valid_visual {
            Some([top, bottom, lh]) => {
                let top = top.clamp(0.0, lh);
                let bottom = bottom.clamp(top, lh);
                let bottom_gap = (lh - bottom).max(0.0);
                let band = (top > EPS || bottom_gap > EPS).then_some((top, bottom));
                let inset = if bottom_gap > EPS { bottom_gap } else { 0.0 };
                (band, inset)
            }
            // Pure pinch-zoom or missing `visualViewport`: never report as keyboard.
            None => (None, 0.0),
        };

        // Desktop hover pointers always track the live layout viewport (window dragging never
        // latches a stale pre-keyboard height). Overlay keyboards still report `keyboard_inset`.
        if !sample.hover_none || keyboard_inset > EPS {
            *self = Self::Baseline { width: layout_w, height: layout_h };
            return WebViewportResolution {
                visual_viewport_y,
                keyboard_inset,
                unoccluded_size: None,
                keyboard_resizes_viewport: false,
            };
        }

        let (unoccluded_size, keyboard_resizes_viewport) = match *self {
            Self::Unset => {
                *self = Self::Baseline { width: layout_w, height: layout_h };
                (None, false)
            }
            Self::Baseline { width, height: baseline_h }
            | Self::Opening { width, baseline_h, .. } => {
                if (layout_w - width).abs() > EPS || layout_h >= baseline_h - EPS {
                    *self = Self::Baseline { width: layout_w, height: layout_h };
                    (None, false)
                } else {
                    let shrink = baseline_h - layout_h;
                    let lvh_stable =
                        sample.large_h.is_finite() && sample.large_h >= baseline_h - EPS;
                    if sample.text_focused && shrink >= MIN_RESIZE_KB_FOCUSED {
                        *self =
                            Self::KeyboardResized { width, baseline_h, last_h: layout_h };
                        (Some((layout_w, baseline_h)), true)
                    } else if !sample.text_focused
                        && lvh_stable
                        && shrink >= MIN_RESIZE_KB_UNFOCUSED_LVH
                    {
                        *self = Self::KeyboardResizedUnfocused {
                            width,
                            baseline_h,
                            last_h: layout_h,
                        };
                        (Some((layout_w, baseline_h)), true)
                    } else if sample.text_focused {
                        // Hold `baseline_h` while an animated `resizes-content` keyboard shrinks
                        // through intermediate frames below the threshold, recording `last_h`
                        // separately so repeated identical samples are not treated as shrinkage.
                        *self = Self::Opening { width, baseline_h, last_h: layout_h };
                        (None, false)
                    } else {
                        *self = Self::Baseline { width: layout_w, height: layout_h };
                        (None, false)
                    }
                }
            }
            Self::KeyboardResizedUnfocused { width, baseline_h, .. } => {
                let lvh_shrunk = sample.large_h.is_finite()
                    && sample.large_h > 0.0
                    && sample.large_h < baseline_h - EPS;
                if (layout_w - width).abs() > EPS
                    || layout_h >= baseline_h - RESIZE_KB_CLOSE_THRESHOLD
                    || (!sample.text_focused && lvh_shrunk)
                {
                    *self = Self::Baseline { width: layout_w, height: layout_h };
                    (None, false)
                } else {
                    if sample.text_focused {
                        *self = Self::KeyboardResized { width, baseline_h, last_h: layout_h };
                    } else {
                        *self = Self::KeyboardResizedUnfocused { width, baseline_h, last_h: layout_h };
                    }
                    (Some((layout_w, baseline_h)), true)
                }
            }
            Self::KeyboardResized { width, baseline_h, .. } => {
                if (layout_w - width).abs() > EPS || layout_h >= baseline_h - RESIZE_KB_CLOSE_THRESHOLD {
                    *self = Self::Baseline { width: layout_w, height: layout_h };
                    (None, false)
                } else {
                    *self = Self::KeyboardResized { width, baseline_h, last_h: layout_h };
                    (Some((layout_w, baseline_h)), true)
                }
            }
        };

        WebViewportResolution {
            visual_viewport_y,
            keyboard_inset,
            unoccluded_size,
            keyboard_resizes_viewport,
        }
    }

    /// Whether the state machine currently classifies the host viewport as shrunk for a
    /// `resizes-content` software keyboard.
    pub(crate) fn is_keyboard_resized(&self) -> bool {
        matches!(*self, Self::KeyboardResized { .. } | Self::KeyboardResizedUnfocused { .. })
    }

    /// Last observed layout viewport height in CSS points, if initialized.
    pub(crate) fn last_layout_height(&self) -> Option<f32> {
        match *self {
            Self::Unset => None,
            Self::Baseline { height, .. } => Some(height),
            Self::Opening { last_h, .. }
            | Self::KeyboardResizedUnfocused { last_h, .. }
            | Self::KeyboardResized { last_h, .. } => Some(last_h),
        }
    }

    /// Invalidates an active [`Self::KeyboardResized`] baseline immediately when the canvas
    /// surface rotates (width changes) or expands back before the DOM `resize` event arrives.
    /// Returns `true` when the runtime's resized-viewport override should be cleared.
    pub(crate) fn on_surface_resize(&mut self, width: f32, height: f32) -> bool {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return false;
        }
        match *self {
            Self::Opening { width: base_w, baseline_h, .. } => {
                if (width - base_w).abs() > EPS || height >= baseline_h - EPS {
                    *self = Self::Baseline { width, height };
                }
                false
            }
            Self::KeyboardResized { width: base_w, baseline_h, .. }
            | Self::KeyboardResizedUnfocused { width: base_w, baseline_h, .. } => {
                if (width - base_w).abs() > EPS || height >= baseline_h - RESIZE_KB_CLOSE_THRESHOLD
                {
                    *self = Self::Baseline { width, height };
                    return true;
                }
                false
            }
            Self::Unset | Self::Baseline { .. } => false,
        }
    }

    /// Drops an active [`Self::KeyboardResized`] state if the primary pointer switches to hover.
    /// Returns `true` when the runtime's resized-viewport override should be cleared.
    pub(crate) fn reset_for_hover(&mut self) -> bool {
        match *self {
            Self::KeyboardResized { .. } | Self::KeyboardResizedUnfocused { .. } => {
                *self = Self::Unset;
                true
            }
            Self::Opening { .. } => {
                *self = Self::Unset;
                false
            }
            Self::Unset | Self::Baseline { .. } => false,
        }
    }
}

/// Parsed browser `visualViewport` vertical band plus pinch-zoom and closed-keyboard displacement flags.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WebVisualViewport {
    /// Resolved unscaled `[top, bottom, layout_h]` band in layout CSS points.
    pub(crate) band: [f32; 3],
    /// True when `visualViewport.scale > 1.01` (legacy `keyboardShift` stays disabled while zoomed).
    pub(crate) zoomed: bool,
    /// True when unzoomed, the virtual keyboard is closed (`layout_h - vh <= RESIZE_KB_CLOSE_THRESHOLD`),
    /// and `visualViewport.offsetTop` remains displaced past 0.5 CSS pt (e.g. stuck iOS pan after
    /// flicking the keyboard down).
    pub(crate) displaced: bool,
}

/// Resolves a raw browser `visualViewport` band `(top, bottom, layout_h)` at pinch-zoom `scale`
/// into an unscaled layout-viewport band, or `None` when invalid or pure pinch-zoom
/// (`(bottom - top) * scale >= layout_h - EPS`).
///
/// Under pinch-zoom (`scale > 1.01`), an open virtual keyboard shrinks the unscaled screen height
/// `unscaled_h = (bottom - top) * scale` below `layout_h`, independent of pan `top` (`offsetTop`)
/// and bottom rubber-band overscroll; reporting `[0.0, unscaled_h, layout_h]` yields exact
/// `keyboard_inset = layout_h - unscaled_h` without feeding zoom-pan `offsetTop` into layout or
/// anchored overlays.
pub(crate) fn resolve_scaled_visual_viewport(
    top: f32,
    bottom: f32,
    layout_h: f32,
    scale: f32,
) -> Option<WebVisualViewport> {
    if !top.is_finite()
        || !bottom.is_finite()
        || !layout_h.is_finite()
        || !scale.is_finite()
        || layout_h <= 0.0
        || scale <= 0.0
        || bottom <= top
    {
        return None;
    }
    if scale <= PINCH_ZOOM_SCALE_THRESHOLD {
        let vh = bottom - top;
        let clamped_top = top.clamp(0.0, layout_h);
        let clamped_bottom = (clamped_top + vh).min(layout_h);
        let displaced = (layout_h - vh) <= RESIZE_KB_CLOSE_THRESHOLD && top.abs() > 0.5;
        if clamped_bottom <= clamped_top {
            return displaced.then_some(WebVisualViewport {
                band: [0.0, layout_h, layout_h],
                zoomed: false,
                displaced: true,
            });
        }
        return Some(WebVisualViewport {
            band: [clamped_top, clamped_bottom, layout_h],
            zoomed: false,
            displaced,
        });
    }
    let unscaled_h = (bottom - top) * scale;
    if !unscaled_h.is_finite() || unscaled_h >= layout_h - EPS {
        return None;
    }
    Some(WebVisualViewport {
        band: [0.0, unscaled_h, layout_h],
        zoomed: true,
        displaced: false,
    })
}

/// Parses a `platform.js` `visual` JSON array (`[top, bottom, layout_h]` when unzoomed or
/// unclamped `[top, top + vh, layout_h, scale]` when pinch-zoomed past `1.01`), returning the
/// resolved unscaled band + zoom flag, or `None` on pure pinch-zoom / invalid input.
pub(crate) fn parse_web_visual_viewport(value: &rune_json::Value) -> Option<WebVisualViewport> {
    let [top, bottom, layout_h] = super::platform_events::parse_visual_viewport(value)?;
    let scale = match value.as_array()?.get(3) {
        None => 1.0,
        Some(s) => s.as_f64()? as f32,
    };
    resolve_scaled_visual_viewport(top, bottom, layout_h, scale)
}

/// Whether a host surface resize from `prev_h` to `next_h` (logical window points) should request
/// `caret_follow` so a focused text field scrolls above a mobile `resizes-content` virtual
/// keyboard.
///
/// Strictly gated on mobile keyboard eligibility (`!embedded && hover_none`) and active
/// `keyboard_resizes_viewport` so ordinary desktop window resizes and embedded canvases never
/// trigger spurious caret scrolling.
pub(crate) fn should_follow_caret_on_surface_resize(
    prev_h: f32,
    next_h: f32,
    embedded: bool,
    hover_none: bool,
    text_focused: bool,
    keyboard_resizes_viewport: bool,
) -> bool {
    if embedded
        || !hover_none
        || !text_focused
        || !keyboard_resizes_viewport
        || !prev_h.is_finite()
        || !next_h.is_finite()
        || next_h <= 0.0
    {
        return false;
    }
    next_h < prev_h - EPS || prev_h <= EPS
}

/// Steps `kb` and pushes the resulting viewport geometry into `rt`.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn apply_web_viewport(
    rt: &mut RuntimeCore,
    kb: &mut WebViewportKeyboard,
    sample: WebViewportSample,
) -> WebViewportApplied {
    let prev_inset = rt.keyboard_inset();
    let prev_resizes = kb.is_keyboard_resized();
    let prev_h = kb.last_layout_height();
    let res = kb.step(sample);
    let next_h = kb.last_layout_height();
    let kb_changed = rt.sync_keyboard_inset(res.keyboard_inset);
    let metrics_dirtied = rt.sync_web_viewport_metrics(
        res.visual_viewport_y,
        res.unoccluded_size,
        res.keyboard_resizes_viewport,
    );
    let mobile_keyboard_eligible = !sample.embedded && sample.hover_none;
    let inset_grew = res.keyboard_inset > prev_inset + EPS;
    let viewport_shrank = matches!((prev_h, next_h), (Some(p), Some(n)) if n < p - EPS);
    let mobile_kb_shrank = matches!(
        *kb,
        WebViewportKeyboard::Opening { .. } | WebViewportKeyboard::KeyboardResized { .. }
    ) && viewport_shrank;
    let resizes_activated = res.keyboard_resizes_viewport && !prev_resizes;
    let caret_follow = sample.text_focused
        && mobile_keyboard_eligible
        && (inset_grew || resizes_activated || mobile_kb_shrank);
    if caret_follow {
        rt.request_caret_follow();
    }
    WebViewportApplied {
        needs_frame: kb_changed || metrics_dirtied || caret_follow,
        has_visual_band: res.visual_viewport_y.is_some(),
        caret_follow,
    }
}

/// Maximum pinched surface pixel area (`4096 × 4096` = 64 MiB RGBA8) so accessibility or trackpad
/// pinch-zoom cannot exhaust GPU/Wasm backing memory. Never downgrades native unpinched DPR.
pub(crate) const MAX_PINCH_SURFACE_PIXELS: u64 = 16_777_216;
/// Upper bound on browser `visualViewport.scale` applied to backing-store resolution.
pub(crate) const MAX_PINCH_ZOOM: f32 = 8.0;
/// Quantization step for pinch-zoomed backing-store scales so smooth pinch gestures avoid
/// reallocating swapchains and text atlases on every fractional scale tick.
pub(crate) const PINCH_SCALE_STEP: f32 = 0.25;

/// Resolved web canvas backing-store physical size, logical CSS viewport, and effective scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WebSurfaceGeometry {
    /// Physical backing-store dimensions clamped to `max_dim` and pinch area budget.
    pub(crate) physical: (u32, u32),
    /// Logical viewport dimensions in CSS points (`physical / scale`).
    pub(crate) viewport: (f32, f32),
    /// Effective device-pixels-per-CSS-point backing scale passed to `RuntimeCore::set_viewport`.
    pub(crate) scale: f32,
}

/// Sanitizes a host `devicePixelRatio` into a finite positive scale (defaulting to `1.0`).
#[inline]
pub(crate) fn sanitize_device_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.max(1e-3)
    } else {
        1.0
    }
}

/// Sanitizes a browser `visualViewport.scale` into `1.0` when unpinched (`<= 1.01` or invalid),
/// or a finite scale clamped to `[1.0, MAX_PINCH_ZOOM]` when pinch-zoomed.
#[inline]
pub(crate) fn sanitize_pinch_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > PINCH_ZOOM_SCALE_THRESHOLD {
        scale.min(MAX_PINCH_ZOOM)
    } else {
        1.0
    }
}

/// Parses the optional 4th element (`scale`) of `platform.js`'s `visual` JSON array, returning
/// `1.0` when absent, invalid, or at/below the pinch-zoom threshold (`1.01`).
pub(crate) fn parse_web_pinch_scale(value: &rune_json::Value) -> f32 {
    value
        .as_array()
        .and_then(|v| v.get(3))
        .and_then(rune_json::Value::as_f64)
        .map_or(1.0, |s| sanitize_pinch_scale(s as f32))
}

/// Whether a web canvas may scale its physical backing store with browser pinch-zoom: restricted
/// to full-window canvases whose active draw mode allows it (GPU or settled CPU).
#[inline]
pub(crate) const fn pinch_scale_eligible(
    embedded: bool,
    document: bool,
    fit_height: bool,
    mode_allows_pinch: bool,
) -> bool {
    !embedded && !document && !fit_height && mode_allows_pinch
}

/// Computes the rounded physical dimensions `(w, h)` for a CSS box at backing scale `scale`.
#[inline]
fn rounded_surface_dims(css_size: (f32, f32), scale: f32) -> (u64, u64) {
    let rw = (css_size.0 as f64 * scale as f64).round().max(1.0) as u64;
    let rh = (css_size.1 as f64 * scale as f64).round().max(1.0) as u64;
    (rw, rh)
}

/// Computes an isotropic scale whose rounded physical dimensions stay within `max_dim` along both
/// axes without squashing the logical aspect ratio.
#[inline]
fn isotropic_dim_capped_scale(css_size: (f32, f32), max_dim: u32) -> f32 {
    let limit = max_dim.max(1) as f64;
    let max_side = (css_size.0 as f64).max(css_size.1 as f64);
    if !max_side.is_finite() || max_side <= 0.0 {
        return 1.0;
    }
    let mut s = (limit / max_side) as f32;
    let limit_u64 = max_dim.max(1) as u64;
    // Guard against f32 rounding nudging the rounded dominant side 1 px past `max_dim`.
    while s > 1e-3 {
        let (rw, rh) = rounded_surface_dims(css_size, s);
        if rw <= limit_u64 && rh <= limit_u64 {
            break;
        }
        s = (s - 1e-4).max(1e-3);
    }
    sanitize_device_scale(s)
}

/// Computes the effective backing-store scale for a canvas of CSS size `css_size` under
/// `device_scale` and browser `pinch_scale`, respecting `max_dim` and [`MAX_PINCH_SURFACE_PIXELS`].
///
/// - When unpinched (`pinch <= 1.01`), preserves exact unquantized fractional `device_scale`
///   without ever downgrading native high-DPI displays (e.g. 6K), unless a side exceeds
///   `max_dim`, in which case the scale caps isotropically so logical aspect ratio never squashes.
/// - When pinched, snaps `device_scale * pinch` to [`PINCH_SCALE_STEP`] (`0.25`) increments never
///   below `base` (when `base` fits `max_dim`), and steps down by [`PINCH_SCALE_STEP`] whenever
///   the **rounded** physical dimensions exceed `max_dim` or `MAX_PINCH_SURFACE_PIXELS.max(base_px)`.
pub(crate) fn pinched_surface_scale(device_scale: f32, pinch_scale: f32, css_size: (f32, f32), max_dim: u32) -> f32 {
    pinched_surface_scale_capped(device_scale, pinch_scale, css_size, max_dim, f32::INFINITY, MAX_PINCH_SURFACE_PIXELS)
}

/// Like [`pinched_surface_scale`], additionally capping pinched scale to `max_dpr` and `max_pixels`.
pub(crate) fn pinched_surface_scale_capped(
    device_scale: f32, pinch_scale: f32, css_size: (f32, f32), max_dim: u32, max_dpr: f32, max_pixels: u64,
) -> f32 {
    let base = sanitize_device_scale(device_scale);
    let pinch = sanitize_pinch_scale(pinch_scale);
    let (cw, ch) = css_size;
    let has_css = cw.is_finite() && ch.is_finite() && cw > 0.0 && ch > 0.0;
    if !has_css {
        if pinch <= 1.0 { return base; }
        let stepped = ((base * pinch) / PINCH_SCALE_STEP).round() * PINCH_SCALE_STEP;
        return stepped.min(max_dpr).max(base);
    }
    let limit_u64 = max_dim.max(1) as u64;
    let (base_rw, base_rh) = rounded_surface_dims(css_size, base);
    if base_rw > limit_u64 || base_rh > limit_u64 {
        return isotropic_dim_capped_scale(css_size, max_dim);
    }
    if pinch <= 1.0 {
        return base;
    }
    let raw = base * pinch;
    let stepped = ((raw / PINCH_SCALE_STEP).round() * PINCH_SCALE_STEP).max(base);
    let limit = limit_u64 as f64;
    let cw64 = cw as f64;
    let ch64 = ch as f64;
    let pixel_budget = max_pixels.max(base_rw.saturating_mul(base_rh));
    let dim_cap = (limit / cw64).min(limit / ch64);
    let area_cap = (pixel_budget as f64 / (cw64 * ch64)).sqrt();
    let cap = dim_cap.min(area_cap).min(max_dpr as f64);
    if !cap.is_finite() || cap <= base as f64 {
        return base;
    }
    let capped = (stepped as f64).min(cap);
    let mut candidate =
        (((capped / PINCH_SCALE_STEP as f64).floor() * PINCH_SCALE_STEP as f64) as f32).max(base);
    while candidate > base {
        let (rw, rh) = rounded_surface_dims(css_size, candidate);
        if rw <= limit_u64 && rh <= limit_u64 && rw.saturating_mul(rh) <= pixel_budget {
            return candidate;
        }
        candidate = (candidate - PINCH_SCALE_STEP).max(base);
    }
    base
}

/// Resolves the physical canvas dimensions, logical viewport, and effective scale for a web
/// surface resize (or `None` when the canvas is zero-sized / suspended).
pub(crate) fn resolve_web_surface_geometry(
    reported: (u32, u32), css_rect: Option<(f32, f32)>, device_scale: f32, pinch_scale: f32,
    pinch_eligible: bool, max_dim: u32,
) -> Option<WebSurfaceGeometry> {
    resolve_web_surface_geometry_for_mode(
        reported, css_rect, device_scale, pinch_scale, pinch_eligible, max_dim, super::draw_mode::WebDrawMode::Gpu,
    )
}

/// Like [`resolve_web_surface_geometry`], applying `mode`'s pinch-zoom DPR and pixel-area limits.
pub(crate) fn resolve_web_surface_geometry_for_mode(
    reported: (u32, u32), css_rect: Option<(f32, f32)>, device_scale: f32, pinch_scale: f32,
    pinch_eligible: bool, max_dim: u32, mode: super::draw_mode::WebDrawMode,
) -> Option<WebSurfaceGeometry> {
    let base = sanitize_device_scale(device_scale);
    let limit = max_dim.max(1);
    let css = css_rect.filter(|&(w, h)| w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0);
    let fixed_base = match css {
        Some((w, h)) => {
            let fix = |got: u32, side: f32| {
                let want = (side * base).round().max(1.0);
                if (got as f32 - want).abs() > base.ceil() + 1.0 {
                    want as u32
                } else {
                    got
                }
            };
            (fix(reported.0, w), fix(reported.1, h))
        }
        None => reported,
    };
    if fixed_base.0 == 0 || fixed_base.1 == 0 {
        return None;
    }
    let css_for_scale = css.unwrap_or((fixed_base.0 as f32 / base, fixed_base.1 as f32 / base));
    let scale = if pinch_eligible {
        let (max_dpr, max_pixels) = mode.pinch_limits();
        pinched_surface_scale_capped(base, pinch_scale, css_for_scale, limit, max_dpr, max_pixels)
    } else if fixed_base.0 > limit || fixed_base.1 > limit {
        isotropic_dim_capped_scale(css_for_scale, limit)
    } else {
        base
    };
    let raw_physical = if (scale - base).abs() > 1e-6 {
        let (rw, rh) = rounded_surface_dims(css_for_scale, scale);
        (rw.min(limit as u64) as u32, rh.min(limit as u64) as u32)
    } else {
        (fixed_base.0.min(limit), fixed_base.1.min(limit))
    };
    let viewport = (raw_physical.0 as f32 / scale, raw_physical.1 as f32 / scale);
    Some(WebSurfaceGeometry { physical: raw_physical, viewport, scale })
}

/// Rescales a physical pixel size recorded at `from_scale` to `to_scale`, preserving zero axes and
/// sanitizing non-positive/non-finite scales via [`sanitize_device_scale`].
#[inline]
pub(crate) fn rescale_physical_size(size: (u32, u32), from_scale: f32, to_scale: f32) -> (u32, u32) {
    let (from, to) = (sanitize_device_scale(from_scale), sanitize_device_scale(to_scale));
    if (to - from).abs() <= 1e-6 { return size; }
    let ratio = to as f64 / from as f64;
    let axis = |v: u32| if v == 0 { 0 } else { (v as f64 * ratio).round().clamp(1.0, u32::MAX as f64) as u32 };
    (axis(size.0), axis(size.1))
}

/// Resolves an `App::web_document` `(view, band)` in CSS points without compounding overscan
/// skirts across repeated fallback resizes.
///
/// Prefers finite positive `large_viewport` (`100lvh`), then `live_window_inner_h`
/// (`window.innerHeight`), then `last_view_css` (prior un-skirted viewport height). When none are
/// available, falls back to `fallback_inner_h / fallback_scale`; if `canvas_is_band` is `true`,
/// keeps that height directly as `band` without adding another `2 * skirt` (and reports `view =
/// 0.0` so later fallback calls remain idempotent).
#[inline]
pub(crate) fn resolve_document_band_css(
    large_viewport: f32,
    live_window_inner_h: Option<f32>,
    last_view_css: Option<f32>,
    fallback_inner_h: u32,
    fallback_scale: f32,
    canvas_is_band: bool,
    scale: f32,
    skirt: f32,
    max_dim: u32,
) -> (f32, f32) {
    let (scale, limit) = (sanitize_device_scale(scale), max_dim.max(1));
    if let Some(view) = [Some(large_viewport), live_window_inner_h, last_view_css]
        .into_iter()
        .flatten()
        .find(|v| v.is_finite() && *v > 0.0)
    {
        return super::startup::band_css_for_view(view, scale, skirt, limit);
    }
    let fallback = if fallback_inner_h == 0 {
        0.0
    } else {
        fallback_inner_h as f32 / sanitize_device_scale(fallback_scale)
    };
    if canvas_is_band { (0.0, fallback) } else { super::startup::band_css_for_view(fallback, scale, skirt, limit) }
}

/// Replaces a host-reported physical `inner_size` when DPR changes from `prev_device_scale` to
/// `device_scale` (e.g. a DOM `"dpr"` event preceding `ResizeObserver`). Leaves `reported`
/// untouched when DPR is unchanged so browser sub-pixel grid rounding stays intact; when DPR
/// changed and `css_rect` is valid and positive, uses exact `(css * next).round()`.
pub(crate) fn normalize_reported_physical_for_dpr(
    reported: (u32, u32),
    css_rect: Option<(f32, f32)>,
    prev_physical: (u32, u32),
    prev_device_scale: f32,
    device_scale: f32,
) -> (u32, u32) {
    let (prev, next) = (sanitize_device_scale(prev_device_scale), sanitize_device_scale(device_scale));
    if (next - prev).abs() <= 1e-6 { return reported; }
    match css_rect {
        Some((w, h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => {
            let want = |side: f32| (side as f64 * next as f64).round().clamp(1.0, u32::MAX as f64) as u32;
            (want(w), want(h))
        }
        None if reported == prev_physical && reported.0 > 0 && reported.1 > 0 => {
            rescale_physical_size(reported, prev, next)
        }
        _ => reported,
    }
}

/// Reconciled CSS viewport and `canvas.style.height` band (CSS points) for `App::web_document`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DocumentSurfaceSync {
    pub(crate) viewport: (f32, f32),
    pub(crate) band_css: f32,
}

/// Whether `App::web_document` keeps a taller GPU backing store on a same-width shrink: only on
/// visible, non-resuming touch (`hover_none`) surfaces with unchanged scale, `current.1 <= max_dim`,
/// and shrink `< MIN_RESIZE_KB_FOCUSED` (transient mobile URL bars without `100lvh`). Desktop,
/// zoom, DPR, covered/resuming, and large mobile shrinks resize CSS and backing store together.
#[inline]
pub(crate) fn should_preserve_document_surface_height(
    current: (u32, u32),
    next: (u32, u32),
    prev_scale: f32,
    next_scale: f32,
    hover_none: bool,
    covered_or_resuming: bool,
    max_dim: u32,
) -> bool {
    let (prev, next_s) = (sanitize_device_scale(prev_scale), sanitize_device_scale(next_scale));
    hover_none
        && !covered_or_resuming
        && next.0 == current.0
        && next.1 < current.1
        && current.1 <= max_dim.max(1)
        && (next_s - prev).abs() <= 1e-6
        && (current.1 - next.1) as f32 / next_s < MIN_RESIZE_KB_FOCUSED
}

/// Reconciles `geom` and `target_band` against `actual_physical` (clamped `>= 1`) so
/// `canvas.style.height`, `set_band`, and `set_viewport` stay 1:1 without vertical squash.
#[inline]
pub(crate) fn reconcile_document_surface_viewport(
    geom: WebSurfaceGeometry,
    actual_physical: (u32, u32),
    target_band: f32,
) -> DocumentSurfaceSync {
    let scale = sanitize_device_scale(geom.scale);
    let (w_px, h_px) = (actual_physical.0.max(1), actual_physical.1.max(1));
    if (w_px, h_px) == geom.physical {
        let band_css = if target_band.is_finite() && target_band > 0.0 && (geom.viewport.1 - target_band).abs() <= 1.0 {
            target_band
        } else {
            geom.viewport.1
        };
        return DocumentSurfaceSync { viewport: geom.viewport, band_css };
    }
    let viewport = (w_px as f32 / scale, h_px as f32 / scale);
    DocumentSurfaceSync { viewport, band_css: viewport.1 }
}

/// Converts a winit physical pointer/touch coordinate (reported at `winit_scale`, i.e. browser
/// `devicePixelRatio`) into Rune's physical backing-store coordinate space (`surface_scale`).
#[inline]
pub(crate) fn scale_winit_physical_point(
    pos: (f64, f64),
    winit_scale: f64,
    surface_scale: f32,
) -> (f64, f64) {
    let surf = surface_scale as f64;
    if !winit_scale.is_finite() || winit_scale <= 0.0 || !surf.is_finite() || surf <= 0.0 {
        return pos;
    }
    let ratio = surf / winit_scale;
    if (ratio - 1.0).abs() <= 1e-6 {
        pos
    } else {
        (pos.0 * ratio, pos.1 * ratio)
    }
}

#[cfg(test)]
#[path = "viewport_keyboard_tests.rs"]
mod tests;
