//! The popover building blocks apps use to draw their own anchored surfaces: where a surface
//! goes ([`anchor_rect`]), mounting it ([`anchored`]), its look ([`raised`]) and a long list
//! inside it ([`fit_scroll`]). [`crate::Popover`], menus and selects are built from the same
//! four.

use rune::{Align, Color, El, ScrollSpec, Side, Transition, col};
use rune_motion::{Effect, Spring, SpringPair, tokens};

use crate::headless::FloatingPlacement;
use crate::{Kit, Placement};

/// Mounts `content` next to the element keyed `anchor_key`, `gap` points away, on the side
/// and alignment of `placement`. It flips to the opposite side when it doesn't fit and clamps
/// to the room the window leaves it on both axes (via [`El::anchored_fit`](rune::El::anchored_fit))
/// when it would otherwise overflow, so long menus and submenus shrink and scroll inside small
/// windows. It appears at once and only fades on close. Push the result into the layer given to
/// [`crate::root`].
///
/// ```
/// # use rune::{col, el};
/// # use rune_kit_core::{Kit, Placement, popover};
/// # let kit = Kit::neutral(true);
/// # let rows = el();
/// # let mut layer = Vec::new();
/// let surface = popover::raised(&kit, col().child(rows), kit.radius.md);
/// layer.push(popover::anchored(&kit, surface, "menu-trigger", Placement::BottomStart, 4.0));
/// ```
pub fn anchored(k: &Kit, content: El, anchor_key: &str, placement: Placement, gap: f32) -> El {
    let fade = Transition {
        insertion: Effect::IDENTITY,
        removal: Effect::opacity(0.0),
        springs: SpringPair::new(tokens::INSTANT, Spring::new(0.25, 0.0)),
        ..Transition::identity()
    };
    // Land nested rows too, so they're opaque and hit-testable on the first frame.
    FloatingPlacement::new(placement)
        .gap(gap)
        .apply(content, anchor_key)
        .transition(fade)
        .instant_changes()
        .motion_intent(rune::MotionIntent::CUT)
        .token_motion(k.motion.overlay)
}

/// Like [`anchored`], placing `content` next to an explicit window-point rect `[x, y, w, h]`
/// (such as a text caret from `Cx::caret`) via [`El::anchored_rect_fit`](rune::El::anchored_rect_fit).
pub fn anchored_rect(k: &Kit, content: El, rect: [f32; 4], placement: Placement, gap: f32) -> El {
    let fade = Transition {
        insertion: Effect::IDENTITY,
        removal: Effect::opacity(0.0),
        springs: SpringPair::new(tokens::INSTANT, Spring::new(0.25, 0.0)),
        ..Transition::identity()
    };
    FloatingPlacement::new(placement)
        .gap(gap)
        .apply_rect(content, rect)
        .transition(fade)
        .instant_changes()
        .motion_intent(rune::MotionIntent::CUT)
        .token_motion(k.motion.overlay)
}

/// Anchors `content` with [`El::anchored_fit`](rune::El::anchored_fit) on all four sides so
/// overflowing dropdowns and side-placed submenus shrink and scroll inside the window.
pub(crate) fn fit(content: El, anchor: &str, side: Side, align: Align, gap: f32) -> El {
    FloatingPlacement::new(Placement::from_parts(side, align)).gap(gap).apply(content, anchor)
}

/// The popover surface style: raised fill (plus any [`Kit::metrics`](crate::Kit::metrics)
/// `popup_backdrop` blur and tint), half-strength border, `radius` corners and the medium shadow.
///
/// ```
/// # use rune::{col, el};
/// # use rune_kit_core::{Kit, popover};
/// # let kit = Kit::neutral(true);
/// # let body = el();
/// let surface = popover::raised(&kit, col().padding(8.0).child(body), kit.radius.md);
/// ```
pub fn raised(k: &Kit, el: El, radius: f32) -> El {
    raised_with(k, el, radius, PopupSurface::default())
}

/// Per-instance overrides for a popup, menu, listbox, hover card or overlay surface: an optional
/// backdrop blur and an optional fill. Unset parts keep the theme's `popup_backdrop` and
/// `surface_raised`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PopupSurface {
    pub(crate) backdrop_blur: Option<f32>,
    pub(crate) surface_fill: Option<Color>,
}

impl PopupSurface {
    pub(crate) fn backdrop_blur(mut self, sigma: f32) -> Self {
        self.backdrop_blur = Some(crate::tokens::metrics::non_neg(sigma));
        self
    }

    pub(crate) fn surface_fill(mut self, fill: Color) -> Self {
        self.surface_fill = Some(fill);
        self
    }
}

/// Optional fixed width, trigger-matching mode, and minimum width floor shared by `Select` and
/// `Combobox` popups. Explicit `fixed` always takes precedence regardless of call order.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct MenuWidth {
    pub(crate) fixed: Option<f32>,
    pub(crate) min: Option<f32>,
    pub(crate) match_trigger: bool,
}

fn trigger_width_bits(r: [f32; 4]) -> u32 {
    if r[2].is_finite() && r[2] > 0.0 { r[2].to_bits() } else { 0 }
}

/// Reads the laid-out width (`r[2]`) of `primary_key` (falling back to `fallback_key` only when
/// `primary_key` is unmounted) via `rune::memo::layout_with`. Returns `None` when unmeasured,
/// outside a view build, or when width is non-positive/non-finite so popups never collapse to `0`.
pub(crate) fn measured_trigger_width(primary_key: &str, fallback_key: Option<&str>) -> Option<f32> {
    let bits = rune::memo::layout_with(primary_key, trigger_width_bits)
        .or_else(|| fallback_key.and_then(|k| rune::memo::layout_with(k, trigger_width_bits)))?;
    (bits != 0).then(|| f32::from_bits(bits))
}

impl MenuWidth {
    pub(crate) fn fixed(mut self, w: f32) -> Self {
        self.fixed = w.is_finite().then_some(w.max(0.0));
        self
    }

    pub(crate) fn min(mut self, w: f32) -> Self {
        self.min = w.is_finite().then_some(w.max(0.0));
        self
    }

    pub(crate) fn match_trigger(mut self) -> Self {
        self.match_trigger = true;
        self
    }

    /// Applies width styling to a content-sized listbox (`Select`).
    pub(crate) fn apply_listbox(self, el: El, anchor_key: &str, default_min: f32, default_max: f32) -> El {
        if let Some(w) = self.fixed {
            return el.w(w);
        }
        if self.match_trigger
            && let Some(tw) = measured_trigger_width(anchor_key, None)
        {
            return el.w(self.min.map_or(tw, |m| tw.max(m)));
        }
        let min_w = if self.match_trigger {
            self.min.filter(|&m| m > 0.0).unwrap_or(default_min)
        } else {
            self.min.unwrap_or(default_min)
        };
        el.min_w(min_w).max_w(default_max.max(min_w))
    }

    /// Resolves the surface width for a fixed-width popup (`Combobox`).
    pub(crate) fn resolve_fixed(self, keys: Option<(&str, &str)>, fallback: f32, default_width: f32) -> f32 {
        if let Some(w) = self.fixed {
            return w;
        }
        let base = if self.match_trigger
            && let Some((primary, secondary)) = keys
            && let Some(tw) = measured_trigger_width(primary, Some(secondary))
        {
            tw
        } else if self.match_trigger && (!fallback.is_finite() || fallback <= 0.0) {
            default_width
        } else {
            fallback
        };
        self.min.map_or(base, |m| base.max(m))
    }
}

/// Resolves the final popup surface fill colour matching `Kit::apply_popup_surface` so decorative
/// attachments (such as [`crate::Popover::arrow`]) match both `Kit::metrics.popup_backdrop` and
/// per-instance `surface_fill` overrides.
pub(crate) fn resolve_popup_fill(k: &Kit, base_fill: Color, override_fill: Option<Color>) -> Color {
    let b = k.popup_backdrop();
    override_fill.or(b.fill).unwrap_or_else(|| {
        if b.fill_alpha >= 1.0 {
            base_fill
        } else {
            k.alpha(base_fill, base_fill.a * b.fill_alpha)
        }
    })
}

/// Resolves the border width and colour shared by [`Popover`](crate::Popover) surfaces and
/// [`raised_with`] from [`PopoverMetrics`](crate::PopoverMetrics).
pub(crate) fn resolve_popup_border(k: &Kit) -> (f32, Color) {
    let pm = k.popover_metrics();
    let color = pm.border_color.unwrap_or_else(|| k.alpha(k.c.std_border, 0.5));
    (pm.border_width, color)
}

pub(crate) fn raised_with(k: &Kit, el: El, radius: f32, surface: PopupSurface) -> El {
    raised_with_shadows(k, el, radius, surface, None)
}

pub(crate) fn raised_with_shadows(
    k: &Kit,
    el: El,
    radius: f32,
    surface: PopupSurface,
    shadows: Option<&[rune::Shadow]>,
) -> El {
    let e = k.apply_popup_surface(
        el.radius(radius),
        k.c.surface_raised,
        surface.backdrop_blur,
        surface.surface_fill,
    );
    let (bw, bc) = resolve_popup_border(k);
    let e = if bw > 0.0 && bc.a > 0.0 { e.border(bw, bc) } else { e };
    match shadows {
        Some(layers) => k.elevate(e, layers),
        None => k.elevate(e, &k.elevation.md),
    }
}

/// Returns `true` for pointer buttons that dismiss a `non_blocking_dismiss` overlay when pressed
/// outside its surface (`Primary`, `Secondary`, and `Middle`). Navigation and auxiliary buttons
/// (`Back`, `Forward`, and `Other`) are ignored to match blocking dismiss scrims.
pub(crate) fn is_outside_dismiss_button(button: rune::PointerButton) -> bool {
    matches!(
        button,
        rune::PointerButton::Primary
            | rune::PointerButton::Secondary
            | rune::PointerButton::Middle
    )
}

/// Returns `true` when any element in `stack` (from [`rune::Tx::elements_at`]) matches a key or
/// key path in `excluded` either by its own [`rune::Picked::key`] or by any `/`-separated
/// ancestor segment in [`rune::Picked::path`], so pressing a nested icon or label inside a
/// trigger button or custom anchor is excluded from non-blocking outside-press dismissal.
pub(crate) fn picked_matches_excluded(stack: &[rune::Picked], excluded: &[String]) -> bool {
    stack.iter().any(|picked| {
        let leaf = picked.key();
        let path = picked.path();
        excluded.iter().any(|key| {
            let k = key.as_str();
            if k.is_empty() {
                return false;
            }
            if leaf == Some(k) {
                return true;
            }
            if k.contains('/') {
                path_matches_segments(path, k)
            } else {
                path.split('/').any(|seg| seg == k)
            }
        })
    })
}

fn path_matches_segments(path: &str, needle: &str) -> bool {
    let p = path.trim_matches('/');
    let n = needle.trim_matches('/');
    if n.is_empty() {
        return false;
    }
    let bytes = p.as_bytes();
    let mut start = 0;
    while let Some(rel) = p[start..].find(n) {
        let idx = start + rel;
        let end = idx + n.len();
        let left_ok = idx == 0 || bytes[idx - 1] == b'/';
        let right_ok = end == bytes.len() || bytes[end] == b'/';
        if left_ok && right_ok {
            return true;
        }
        start = idx + p[idx..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// A list's rows in a scroll viewport that shrinks with the fitted surface from [`anchored`],
/// so a list longer than the window has room for scrolls, its edges fading. Put it in a
/// column with `.min_h(0.0)` up to the surface.
///
/// ```
/// # use rune::{El, col};
/// # use rune_kit_core::popover;
/// # let rows: Vec<El> = Vec::new();
/// let body = col().min_h(0.0).child(popover::fit_scroll(col().children(rows)));
/// ```
pub fn fit_scroll(rows: El) -> El {
    // A revealed row stops clear of the half-row fade at a scrolling edge.
    const FADE: f32 = 16.0;
    col()
        .key("scroll")
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .scroll_edge_fade(FADE)
        .scroll_margin(FADE)
        .child(rows)
}

pub(crate) fn scroll_area_key(key: &str) -> String {
    [key, "-scroll-area"].concat()
}

pub(crate) fn fit_scroll_bar(k: &Kit, key: &str, rows: El) -> El {
    crate::scroll_bar(k, &scroll_area_key(key), "scroll", fit_scroll(rows)).w_full().shrink().min_h(0.0)
}

/// Where a surface of `size` (width, height) goes next to `trigger` (x0, y0, x1, y1) in a
/// `window` of that size: the rect [`anchored`] places it at. It sits `gap` points from the
/// trigger on the side and alignment of `placement`, flips to the opposite side when it
/// doesn't fit, then stays 8 points inside the window.
///
/// ```
/// # extern crate rune_kit_core as rune_kit;
/// use rune_kit::{Placement, popover};
/// // A 100 x 80 menu under a trigger near the bottom of a 400 x 300 window flips above it.
/// let r = popover::anchor_rect([20.0, 250.0, 60.0, 270.0], (100.0, 80.0), Placement::BottomStart, 4.0, (400.0, 300.0));
/// assert_eq!(r, [20.0, 166.0, 120.0, 246.0]);
/// ```
pub fn anchor_rect(trigger: [f32; 4], size: (f32, f32), placement: Placement, gap: f32, window: (f32, f32)) -> [f32; 4] {
    FloatingPlacement::new(placement).gap(gap).compute(trigger, size, window).rect
}

#[cfg(test)]
#[path = "popover_tests.rs"]
mod tests;
