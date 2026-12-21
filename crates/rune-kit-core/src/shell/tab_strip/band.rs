//! Virtualization band intersection, drag landing slot, and stationary opaque edge scrims for
//! [`TabStrip`](super::TabStrip).

use std::collections::HashMap;
use std::f32::consts::PI;
use std::rc::Rc;

use rune::{Color, El, Live, ScrollFade, ScrollPos, col, el};

use super::auto_scroll;

/// Maximum cached scrim live-handle pairs per runtime before pruning unreferenced strips.
const KEPT_SCRIMS: usize = 64;

#[derive(Default)]
struct ScrimMap(HashMap<String, Rc<[Live<f32>; 2]>>);

fn scrim_fracs(scroll_key: &str) -> Rc<[Live<f32>; 2]> {
    let slot = rune::runtime_slot(ScrimMap::default, None);
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    if let Some(hit) = map.get(scroll_key) {
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_SCRIMS {
        map.retain(|_, v| Rc::strong_count(v) > 1);
        if map.len() >= KEPT_SCRIMS {
            map.clear();
        }
    }
    let created = Rc::new([Live::new(0.0), Live::new(0.0)]);
    map.insert(scroll_key.to_owned(), Rc::clone(&created));
    created
}

/// Infers horizontal RTL layout from unambiguous unscrolled Taffy geometry (`list_key` anchored
/// to `scroll_key`'s physical right edge rather than left edge) so initial-mount layout-read
/// passes select the right-edge band before `on_scroll_offset` runs. Equal-width strips return
/// `None` so nested mixed-direction strips defer to the viewport's reported `ScrollPos::direction`.
fn inferred_rtl_from_layout(list_key: &str, scroll_key: &str) -> Option<bool> {
    let scroll_edges = rune::memo::layout_with(scroll_key, |r| {
        (r[0].round() as i32, (r[0] + r[2]).round() as i32)
    })?;
    let list_edges = rune::memo::layout_with(list_key, |r| {
        (r[0].round() as i32, (r[0] + r[2]).round() as i32)
    })?;
    let left_err = (list_edges.0 - scroll_edges.0).abs();
    let right_err = (list_edges.1 - scroll_edges.1).abs();
    (left_err != right_err).then_some(right_err < left_err)
}

/// Resolves whether a horizontal strip lays out right-to-left, preferring unambiguous unscrolled
/// Taffy geometry before the viewport's reported `ScrollPos::direction`.
pub(super) fn resolve_rtl_x(
    list_key: &str,
    scroll_key: &str,
    vertical: bool,
    auto: &auto_scroll::View,
) -> bool {
    !vertical
        && inferred_rtl_from_layout(list_key, scroll_key)
            .or_else(|| auto_scroll::reported_rtl(auto))
            .unwrap_or(false)
}

/// The stretch of the strip whose tabs are built, in points along it from its first tab: the
/// intersection of `scroll_key`'s window-space span with `[0.0, win_axis]` relative to
/// `list_key`'s window-space origin (or physical right edge under horizontal RTL), quantized to
/// whole steps of `step` with one step of overscan on each side. Quantizing inside
/// `window_layout_with` ensures scrolling re-runs the view once per step rather than every frame;
/// before first layout it falls back to `fallback`.
pub(super) fn band(
    list_key: &str,
    scroll_key: &str,
    vertical: bool,
    auto: &auto_scroll::View,
    step: f32,
    fallback: f32,
) -> (f32, f32) {
    let a = usize::from(vertical);
    let rtl_x = resolve_rtl_x(list_key, scroll_key, vertical, auto);
    let win_axis = if vertical { rune::memo::window_height() } else { rune::memo::window_width() }
        .filter(|&v| v > 0.0);
    let scroll_span = rune::memo::window_layout_with(scroll_key, move |w| {
        let lo = w[a].max(0.0);
        let hi = win_axis.map_or(w[a] + w[2 + a], |win| (w[a] + w[2 + a]).min(win));
        if hi <= lo {
            None
        } else {
            Some(((lo / step).floor() as i32, (hi / step).ceil() as i32))
        }
    });
    let list_edge = rune::memo::window_layout_with(list_key, move |w| {
        if rtl_x { ((w[0] + w[2]) / step).ceil() as i32 } else { (w[a] / step).floor() as i32 }
    });
    match (scroll_span, list_edge) {
        (Some(Some((lo_q, hi_q))), Some(edge_q)) if rtl_x => {
            ((edge_q - hi_q - 1) as f32 * step, (edge_q - lo_q + 1) as f32 * step)
        }
        (Some(Some((lo_q, hi_q))), Some(edge_q)) => {
            ((lo_q - edge_q - 1) as f32 * step, (hi_q - edge_q + 1) as f32 * step)
        }
        (Some(None), Some(_)) => (0.0, 0.0),
        _ => {
            let shows = (fallback / step).ceil() as i32;
            (-step, (2 + shows) as f32 * step)
        }
    }
}

/// The slot a tab dragged in from another strip lands in at `point` (view points): after each
/// unpinned tab whose middle the point has passed, measured with each tab's own length (`pitches`)
/// from where the strip's viewport drew and how far it has scrolled.
pub(super) fn landing_slot(
    pitches: &[f32],
    room: &[f32],
    pinned: usize,
    point: [f32; 2],
    auto: &auto_scroll::View,
    vertical: bool,
    rtl_x: bool,
) -> usize {
    let along = auto_scroll::along_at_point(auto, point, vertical, rtl_x);
    rune_headless::tab_strip::landing_slot_along(pitches, room, pinned, along)
}

/// Total vertical extent of a strip's list used as `flex-basis` on the internal vertical
/// `.scroll(..)` viewport alone (always inside a column wrapper, never on the strip root or scrim
/// wrapper). Unbounded `MaxContent` ancestors (such as an outer scroll container's content column)
/// receive the full height instead of collapsing the scroll viewport to 0 pt, while the root keeps
/// `flex-basis: 0` from `.grow(1.0)` so horizontal parents never interpret content height as width
/// and bounded columns share space without starving growing siblings.
pub(super) fn vertical_content_height(
    pitches: &[f32],
    room: &[f32],
    gap: f32,
    incoming: f32,
    fade: f32,
) -> f32 {
    let tabs: f32 = pitches.iter().copied().sum();
    let extra: f32 = room.iter().copied().sum();
    let edge_gap = if pitches.iter().any(|&p| p > 0.0) { gap } else { 0.0 };
    (tabs + extra + incoming - edge_gap + fade).max(0.0)
}

/// Attaches edge feathering to a vertical tab strip's scroll viewport. When `base` is opaque
/// (`base.a >= 1.0`), uses stationary top and bottom `linear_gradient` scrims driven by
/// `on_scroll_offset` `Live<f32>` `live_h_frac` so the strip avoids allocating an offscreen
/// `Kind::Layer` pass; translucent surfaces fall back to `ScrollFade::feather`.
pub(super) fn wrap_vertical_scrims(scroll: El, scroll_key: &str, fade: f32, base: Color) -> El {
    if fade <= 0.0 {
        return scroll;
    }
    if base.a < 1.0 {
        return scroll.scroll_fade(ScrollFade::feather(fade));
    }
    let fracs = scrim_fracs(scroll_key);
    let update = Rc::clone(&fracs);
    let scroll = scroll.chain_scroll_offset(move |at: ScrollPos| {
        let max = at.max[1].max(0.0);
        let offset = at.offset[1].clamp(0.0, max);
        update[0].set((offset / fade).clamp(0.0, 1.0));
        update[1].set(((max - offset) / fade).clamp(0.0, 1.0));
    });
    let clear = base.alpha(0.0);
    let top_scrim = el()
        .key([scroll_key, "-fade-top"].concat())
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(fade)
        .origin(0.5, 0.0)
        .linear_gradient(PI, [(0.0, base), (1.0, clear)])
        .live_h_frac(&fracs[0])
        .inert()
        .a11y_hidden();
    let bottom_scrim = el()
        .key([scroll_key, "-fade-bottom"].concat())
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(fade)
        .origin(0.5, 1.0)
        .linear_gradient(0.0, [(0.0, base), (1.0, clear)])
        .live_h_frac(&fracs[1])
        .inert()
        .a11y_hidden();
    col()
        .key([scroll_key, "-scrims"].concat())
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(scroll)
        .child(top_scrim)
        .child(bottom_scrim)
}

/// Wraps a vertical tab strip's scroll viewport with edge scrims and an optional scroll bar.
pub(super) fn wrap_vertical_scroll(
    scroll: El,
    scroll_key: &str,
    fade: f32,
    base: Color,
    bar: Option<crate::ScrollBarStyle>,
) -> El {
    let uses_scrim_wrapper = fade > 0.0 && base.a >= 1.0;
    match (uses_scrim_wrapper, bar) {
        (true, Some(style)) => crate::scroll_bar::attach_in_wrapper(style, scroll_key, scroll, |vp| {
            wrap_vertical_scrims(vp, scroll_key, fade, base)
        }),
        (true, None) => wrap_vertical_scrims(scroll, scroll_key, fade, base),
        (false, Some(style)) => {
            crate::ScrollBar::scroll_bar_styled(wrap_vertical_scrims(scroll, scroll_key, fade, base), style)
        }
        (false, None) => wrap_vertical_scrims(scroll, scroll_key, fade, base),
    }
}

/// Wraps a horizontal tab strip's scroll viewport with optional overflow chevrons and scroll bar.
pub(super) fn wrap_horizontal_scroll(
    scroll: El,
    scroll_key: &str,
    row_height: f32,
    base: Color,
    chevrons: bool,
    bar: Option<crate::ScrollBarStyle>,
    k: &crate::Kit,
) -> El {
    let bar = bar.map(|s| s.horizontal());
    match (chevrons, bar) {
        (true, Some(style)) => crate::scroll_bar::attach_in_wrapper(style, scroll_key, scroll, |vp| {
            crate::ScrollOverflow::new(scroll_key.to_owned(), vp)
                .fill(base)
                .build(k)
                .h(row_height)
                .shrink()
                .min_w(0.0)
        }),
        (true, None) => crate::ScrollOverflow::new(scroll_key.to_owned(), scroll)
            .fill(base)
            .build(k)
            .h(row_height)
            .shrink()
            .min_w(0.0),
        (false, Some(style)) => crate::ScrollBar::scroll_bar_styled(scroll, style),
        (false, None) => scroll,
    }
}
