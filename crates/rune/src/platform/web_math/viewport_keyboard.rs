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
pub(crate) fn parse_web_visual_viewport(value: &serde_json::Value) -> Option<WebVisualViewport> {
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

#[cfg(test)]
#[path = "viewport_keyboard_tests.rs"]
mod tests;
