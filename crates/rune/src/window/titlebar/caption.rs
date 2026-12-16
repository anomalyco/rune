//! The Windows caption buttons as elements, drawn as Electron's `titleBarOverlay` draws them
//! (Chromium's Windows 11 icon painter): a 10 px symbol with a stroke of one device pixel,
//! hover and press washes of the symbol colour, and a red close button.
//!
//! A Linux frame's buttons (`Caption::layout`) are GNOME's instead: the same symbols on
//! round washes of the symbol colour, which the pointer presses as it does any element. Its
//! resize edges are elements too (`edges`).

use std::rc::Rc;

use crate::el::{el, row, text};
#[cfg(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless", test))]
use crate::{Color, El, LineCap, ResizeEdge, Shape};
#[cfg(not(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless", test)))]
use crate::{Color, El, ResizeEdge};

#[cfg(any(target_os = "windows", feature = "headless", test))]
use super::{Caption, CaptionButton, CaptionState, Titlebar, linux};
#[cfg(not(any(target_os = "windows", feature = "headless", test)))]
use super::{Caption, CaptionButton, Titlebar, linux};

/// The close button's hover fill, Windows' own red.
#[cfg(any(target_os = "windows", feature = "headless", test))]
const CLOSE_RED: Color = Color { r: 0.807_5, g: 0.005_8, b: 0.016_9, a: 1.0 };
/// Washes over the other buttons, as fractions of the symbol colour's alpha.
#[cfg(any(target_os = "windows", feature = "headless", test))]
const HOVER_ALPHA: f32 = 0x1A as f32 / 255.0;
#[cfg(any(target_os = "windows", feature = "headless", test))]
const PRESSED_ALPHA: f32 = 0x33 as f32 / 255.0;
/// The close button's red while pressed.
#[cfg(any(target_os = "windows", feature = "headless", test))]
const CLOSE_PRESSED_ALPHA: f32 = 0x98 as f32 / 255.0;
/// A disabled button's symbol, as a fraction of the symbol colour's alpha: Windows 11's
/// disabled text.
const DISABLED_ALPHA: f32 = 0x5C as f32 / 255.0;

/// A round button's circle, in points: libadwaita's window controls.
const ROUND_CIRCLE: f32 = 24.0;
/// The room a round button takes of the row: its circle and 5 points either side.
const ROUND_CELL: f32 = 34.0;
/// Points between two round buttons' cells.
const ROUND_GAP: f32 = 3.0;
/// Points between the row of round buttons and the window's edge.
const ROUND_PAD: f32 = 7.0;
/// A round button's wash at rest, under the pointer and pressed, as fractions of the symbol
/// colour's alpha: libadwaita's window controls.
const ROUND_ALPHA: f32 = 0.1;
const ROUND_HOVER_ALPHA: f32 = 0.15;
const ROUND_PRESSED_ALPHA: f32 = 0.3;
/// Windows 11 caption button hover wash fade-out duration (`150 ms` linear; hover enter and
/// press transitions snap immediately).
#[cfg(any(target_os = "windows", feature = "headless", test))]
const HOVER_FADE_SECS: f32 = 0.15;
/// Windows 11 close symbol cross-fade duration when leaving hover or press (`100 ms` linear).
#[cfg(any(target_os = "windows", feature = "headless", test))]
const CLOSE_SYMBOL_FADE_SECS: f32 = 0.1;
/// libadwaita's round window control transition: `200 ms` `ease-out-quad`, proportionally
/// shortened on mid-flight reversal.
const ROUND_MOTION: crate::Anim =
    crate::Curve::tween_proportional(0.2, crate::Easing::cubic(0.25, 0.46, 0.45, 0.94));
/// Compact GPU system headerbar fill in linear sRGB (dark `#282828`, light `#EBEBEB`).
const SYSTEM_BAR_DARK: Color = Color { r: 0.021_2, g: 0.021_2, b: 0.021_2, a: 1.0 };
const SYSTEM_BAR_LIGHT: Color = Color { r: 0.830_8, g: 0.830_8, b: 0.830_8, a: 1.0 };
/// Bottom hairline divider and title text alpha over the system headerbar.
const SYSTEM_BAR_BORDER_ALPHA: f32 = 0.12;
const SYSTEM_BAR_TITLE_ALPHA: f32 = 0.92;
const SYSTEM_BAR_TITLE_SIZE: f32 = 13.0;
const SYSTEM_BAR_TITLE_WEIGHT: f32 = 600.0;
const SYSTEM_BAR_TITLE_PAD: f32 = 12.0;
/// Multiplication-sign (`×`) size ratio relative to the `10 pt` symbol box and weight for flat
/// lean-build close buttons.
#[cfg(any(not(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless")), test))]
const CLOSE_GLYPH_SCALE: f32 = 1.4;
#[cfg(any(not(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless")), test))]
const CLOSE_GLYPH_WEIGHT: f32 = 400.0;

/// Installs [`crate::Transition::none`] without calling `El::transition`, so window chrome does
/// not register `LAYER_EFFECTS_HOOK` solely to suppress mount/unmount fades.
#[inline]
fn no_transition(mut e: El) -> El {
    e.cold_mut().transition = Some(Box::new(crate::Transition::none()));
    e
}

/// Snapped height, in view points, of Rune's compact GPU system headerbar at backing
/// `window_scale` and `zoom`, shared between `FRAME_KEY` padding and `Cx::window_size`.
pub(crate) fn system_bar_height(height: f32, window_scale: f32, zoom: f32) -> f32 {
    (height * window_scale).round().max(1.0) / window_scale / zoom
}

/// A button's width and height in points at `scale`, each a whole number of pixels.
pub(super) fn size(height: f32, scale: f32) -> (f32, f32) {
    let snap = |pt: f32| (pt * scale).round().max(1.0) / scale;
    (snap(Titlebar::CAPTION_BUTTON_WIDTH), snap(height))
}

/// Points a row of `n` round buttons takes from the window's edge at `scale`: each part a whole
/// number of pixels, as `round_buttons` lays them out.
pub(super) fn round_width(n: usize, scale: f32) -> f32 {
    if n == 0 { return 0.0; }
    let snap = |pt: f32| (pt * scale).round().max(1.0) / scale;
    snap(ROUND_PAD) + snap(ROUND_CELL) * n as f32 + snap(ROUND_GAP) * (n - 1) as f32
}

/// The view's root under the caption buttons, in a frame of Rune's own the window's size: the
/// buttons sit at the window's top-right corner whatever the root's border, clip or transform,
/// and stay in reach of the pointer and assistive technology while the view holds a modal
/// (`Runtime::refresh_modal_index`). `symbol` is the glyph colour (`Cx::caption_color`). A
/// full-screen window keeps the frame with no buttons in it, so the view's paths stay. `scale`
/// is the view's (device pixels per view point) and `zoom` its `Cx::zoom`: the buttons keep the
/// window's size at every zoom, as Electron's `titleBarOverlay` does. A Linux frame's
/// resize edges lie over the view and under the buttons.
pub(crate) fn frame(
    root: El,
    caption: &Caption,
    title: Option<&str>,
    dark: bool,
    symbol: Color,
    (scale, zoom): (f32, f32),
    fit_height: bool,
) -> El {
    let root = if fit_height { root.w_full() } else { root.w_full().h_full() };
    let shown = !caption.buttons().is_empty();
    let show_bar = caption.system_bar && !caption.hidden;
    let window = scale / zoom;
    let bar_h = system_bar_height(caption.height, window, zoom);
    let csd_radius = if caption.csd_radius > 0.0 { caption.csd_radius / zoom } else { 0.0 };
    let outer = no_transition(el().key(FRAME_KEY));
    let outer = if show_bar { outer.pt(bar_h) } else { outer };
    outer
        .child(root)
        .children(show_bar.then(|| system_headerbar(caption, title, dark, symbol, bar_h, (scale, zoom))))
        .children(caption.edges.any().then(|| edges(EDGES_KEY, zoom, caption.edges)))
        .children(shown.then(|| buttons(caption, symbol, scale, zoom)))
        .children((csd_radius > 0.0).then(|| csd_border(csd_radius, symbol, zoom)))
}

/// Wraps the view's root in [`FRAME_KEY`] with interior resize bands ([`SERVER_EDGES_KEY`]) over
/// it for Wayland `DecorationMode::Server` windows. Keeping the frame when `sides` is empty
/// (for example in full screen or maximized) keeps the view's element paths stable. Unlike
/// [`EDGES_KEY`], [`SERVER_EDGES_KEY`] stays outside `ModalScope` so a press on an edge while
/// a modal is open dismisses the modal instead of resizing.
pub(crate) fn resize_edges_frame(root: El, sides: linux::Sides, zoom: f32, fit_height: bool) -> El {
    let root = if fit_height { root.w_full() } else { root.w_full().h_full() };
    no_transition(el().key(FRAME_KEY)).child(root).children(sides.any().then(|| edges(SERVER_EDGES_KEY, zoom, sides)))
}

/// The frame `frame` puts around the view's root.
pub(crate) const FRAME_KEY: &str = "rune-frame";
/// Rune's compact GPU system headerbar strip in it (default SSD-less Wayland windows).
pub(crate) const HEADERBAR_KEY: &str = "rune-headerbar";
/// The row of caption buttons in it.
pub(crate) const BUTTONS_KEY: &str = "rune-caption";
/// A Linux own-frame's resize edges in it (kept in `ModalScope`).
pub(crate) const EDGES_KEY: &str = "rune-frame-edges";
/// Interior resize bands for Wayland `DecorationMode::Server` (kept outside `ModalScope`).
pub(crate) const SERVER_EDGES_KEY: &str = "rune-resize-edges";
/// The 1 pt perimeter hairline border ring around a floating Linux/Wayland CSD window.
pub(crate) const BORDER_KEY: &str = "rune-frame-border";

/// Subtle 1 pt perimeter hairline ring around a floating Linux/Wayland own-frame window so its
/// rounded contour separates cleanly from overlapping windows on compositors without shadows.
fn csd_border(csd_radius: f32, symbol: Color, zoom: f32) -> El {
    no_transition(el().key(BORDER_KEY))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .border(1.0 / zoom, symbol.alpha(symbol.a * SYSTEM_BAR_BORDER_ALPHA))
        .radius(csd_radius)
        .inert()
        .a11y_hidden()
}

/// The band inside the window's edges that resizes it: `linux::EDGE` window points deep along
/// each of `sides`, and `linux::CORNER` along both sides of a corner for the diagonals, where
/// both of them resize. Each part is a `.window_resize()` element, so the pointer shows the
/// resize cursor over it and a press there goes to the compositor, not to what the view drew
/// under it. A side omitted from `sides` has no band, and the band beside it runs to that end.
fn edges(key: &'static str, zoom: f32, sides: linux::Sides) -> El {
    use ResizeEdge::{East, North, NorthEast, NorthWest, South, SouthEast, SouthWest, West};
    // Window points, drawn in the view's.
    let (e, c) = (linux::EDGE / zoom, linux::CORNER / zoom);
    let near = Some(0.0);
    let band = |key: &'static str, edge: ResizeEdge, [left, top, right, bottom]: [Option<f32>; 4], (w, h): (Option<f32>, Option<f32>)| {
        let part = el().key(key).pin(left, top, right, bottom).window_resize(edge).a11y_hidden();
        let part = if let Some(w) = w { part.w(w) } else { part };
        if let Some(h) = h { part.h(h) } else { part }
    };
    // A corner is two arms, one along each of its sides.
    let arms = |x: &'static str, y: &'static str, edge: ResizeEdge, at: [Option<f32>; 4]| {
        [band(x, edge, at, (Some(c), Some(e))), band(y, edge, at, (Some(e), Some(c)))]
    };
    let (nw, ne) = (sides.top && sides.left, sides.top && sides.right);
    let (sw, se) = (sides.bottom && sides.left, sides.bottom && sides.right);
    // A side's band stops short of a corner that has arms.
    let inset = |corner: bool| Some(if corner { c } else { 0.0 });
    let mut parts = Vec::with_capacity(12);
    if sides.top { parts.push(band("n", North, [inset(nw), near, inset(ne), None], (None, Some(e)))); }
    if sides.bottom { parts.push(band("s", South, [inset(sw), None, inset(se), near], (None, Some(e)))); }
    if sides.left { parts.push(band("w", West, [near, inset(nw), None, inset(sw)], (Some(e), None))); }
    if sides.right { parts.push(band("e", East, [None, inset(ne), near, inset(se)], (Some(e), None))); }
    if nw { parts.extend(arms("nw-x", "nw-y", NorthWest, [near, near, None, None])); }
    if ne { parts.extend(arms("ne-x", "ne-y", NorthEast, [None, near, near, None])); }
    if sw { parts.extend(arms("sw-x", "sw-y", SouthWest, [near, None, None, near])); }
    if se { parts.extend(arms("se-x", "se-y", SouthEast, [None, None, near, near])); }
    no_transition(el().key(key).dir(crate::Direction::Ltr).pin(near, near, near, near)).children(parts)
}
/// Rune's compact 36 pt GPU system headerbar strip for default Wayland windows on compositors
/// without server-side decorations: draggable titlebar fill, centered truncated window title
/// clear of the button cluster, and a 1-device-pixel bottom hairline.
fn system_headerbar(
    caption: &Caption,
    title: Option<&str>,
    dark: bool,
    symbol: Color,
    bar_h: f32,
    (scale, zoom): (f32, f32),
) -> El {
    let window = scale / zoom;
    let bg = if dark { SYSTEM_BAR_DARK } else { SYSTEM_BAR_LIGHT };
    let border = symbol.alpha(symbol.a * SYSTEM_BAR_BORDER_ALPHA);
    let inset_x = (caption.width(window) / zoom) + SYSTEM_BAR_TITLE_PAD / zoom;
    let title_el = title.filter(|t| !t.is_empty()).map(|t| {
        text(t)
            .key("rune-headerbar-title")
            .font(crate::TextStyle::new(SYSTEM_BAR_TITLE_SIZE / zoom, SYSTEM_BAR_TITLE_WEIGHT))
            .color(symbol.alpha(symbol.a * SYSTEM_BAR_TITLE_ALPHA))
            .truncate()
            .a11y_hidden()
    });
    let hairline = el()
        .key("rune-headerbar-divider")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(1.0 / scale)
        .fill(border)
        .a11y_hidden();
    let bar = no_transition(row().key(HEADERBAR_KEY))
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(bar_h)
        .px(inset_x)
        .center()
        .fill(bg)
        .preserve_focus_on_press(true)
        .children(title_el)
        .child(hairline);
    if caption.maximized || caption.maximizable {
        bar.window_drag()
    } else {
        bar.window_drag_only()
    }
}

/// The buttons pinned to the frame's top-right corner (top-left mirrored), over everything the
/// view drew.
fn buttons(caption: &Caption, symbol: Color, scale: f32, zoom: f32) -> El {
    if caption.layout.is_some() { return round_buttons(caption, symbol, scale, zoom); }
    #[cfg(any(target_os = "windows", feature = "headless", test))]
    {
        // Sized in window points at the window's scale, then drawn in the view's points.
        let window = scale / zoom;
        let (w, h) = size(caption.height, window);
        let (w, h) = (w / zoom, h / zoom);
        // Mirrored, the row sits at the top-left with Close first (`Caption::rects`).
        let (left, right) = if caption.mirrored { (Some(0.0), None) } else { (None, Some(0.0)) };
        let buttons: Vec<El> = caption.buttons().iter().map(|&button| caption_button(caption, button, symbol, (w, h), (scale, window))).collect();
        let buttons = if caption.mirrored { buttons.into_iter().rev().collect() } else { buttons };
        no_transition(row().key(BUTTONS_KEY).dir(crate::Direction::Ltr).pin(left, Some(0.0), right, None)).children(buttons)
    }
    #[cfg(not(any(target_os = "windows", feature = "headless", test)))]
    {
        debug_assert!(
            false,
            "Windows caption buttons (`layout: None`) are unreachable outside Windows/headless/test builds",
        );
        no_transition(row().key(BUTTONS_KEY))
    }
}

#[cfg(any(target_os = "windows", feature = "headless", test))]
fn caption_button(caption: &Caption, button: CaptionButton, symbol: Color, (w, h): (f32, f32), scales: (f32, f32)) -> El {
    let enabled = caption.enabled(button);
    if !enabled {
        let ink = symbol.alpha(symbol.a * DISABLED_ALPHA);
        return button_el(caption, button)
            .size(w, h)
            .child(symbol_el(button, caption.maximized, ink, (w, h), scales).key("symbol"));
    }
    let hovered_only = matches!(caption.state, CaptionState::Hovered(b) if b == button);
    let pressed_over = matches!(caption.state, CaptionState::Pressed { button: b, over: true } if b == button);
    let pressing = matches!(caption.state, CaptionState::Pressed { button: b, .. } if b == button);
    let (hover_fill, press_fill) = match button {
        CaptionButton::Close => (CLOSE_RED, CLOSE_RED.alpha(CLOSE_PRESSED_ALPHA)),
        _ => (symbol.alpha(symbol.a * HOVER_ALPHA), symbol.alpha(symbol.a * PRESSED_ALPHA)),
    };
    // Omit hover-wash while pressing (with Transition::none()) so pressing cancels any in-flight
    // hover-leave fade on frame 0 — even alongside a simultaneous Tx::instant() commit — and never
    // stacks behind press-wash.
    let hover_wash = (!pressing).then(|| {
        let hover_motion = if hovered_only {
            crate::Anim::INSTANT
        } else {
            crate::Curve::tween_proportional(HOVER_FADE_SECS, crate::Easing::LINEAR)
        };
        no_transition(
            el()
                .key("hover-wash")
                .absolute(0.0, 0.0)
                .size(w, h)
                .fill(hover_fill)
                .opacity(if hovered_only { 1.0 } else { 0.0 })
                .opacity_motion(hover_motion),
        )
        .a11y_hidden()
    });
    let press_wash = el()
        .key("press-wash")
        .absolute(0.0, 0.0)
        .size(w, h)
        .fill(press_fill)
        .opacity(if pressed_over { 1.0 } else { 0.0 })
        .opacity_motion(crate::Anim::INSTANT)
        .a11y_hidden();
    let symbol_node = if button == CaptionButton::Close {
        let active = hovered_only || pressed_over;
        let symbol_motion = if active {
            crate::Anim::INSTANT
        } else {
            crate::Curve::tween_proportional(CLOSE_SYMBOL_FADE_SECS, crate::Easing::LINEAR)
        };
        el()
            .key("symbols")
            .absolute(0.0, 0.0)
            .size(w, h)
            .dissolve()
            .a11y_hidden()
            .child(
                symbol_el(button, caption.maximized, symbol, (w, h), scales)
                    .key("symbol")
                    .opacity(if active { 0.0 } else { 1.0 })
                    .opacity_motion(symbol_motion),
            )
            .child(
                symbol_el(button, caption.maximized, Color::WHITE, (w, h), scales)
                    .key("symbol-active")
                    .opacity(if active { 1.0 } else { 0.0 })
                    .opacity_motion(symbol_motion),
            )
    } else {
        symbol_el(button, caption.maximized, symbol, (w, h), scales).key("symbol")
    };
    let e = button_el(caption, button)
        .size(w, h)
        .motion_intent(crate::MotionIntent::CUT | crate::MotionIntent::COMPOSITE)
        .children(hover_wash)
        .child(press_wash)
        .child(symbol_node);
    // The mouse presses them through the window procedure; assistive technology invokes these.
    acting(e, button)
}

/// A Linux frame's buttons: round, in a row at the frame's top-right corner (top-left
/// mirrored), each centred in the titlebar's height. The row keeps the window's size at every
/// zoom, as the Windows buttons do; only the circles take the pointer, so the titlebar between
/// them still moves the window.
fn round_buttons(caption: &Caption, symbol: Color, scale: f32, zoom: f32) -> El {
    let window = scale / zoom;
    // A whole number of pixels in window points, in the view's points.
    let snap = |pt: f32| (pt * window).round().max(1.0) / window / zoom;
    let (cell, d, h) = (snap(ROUND_CELL), snap(ROUND_CIRCLE), snap(caption.height));
    let cells: Vec<El> = caption.buttons().iter()
        .map(|&button| row().size(cell, h).center().child(round_button(caption, button, symbol, d, (scale, window))))
        .collect();
    let cells: Vec<El> = if caption.mirrored { cells.into_iter().rev().collect() } else { cells };
    let (left, right) = if caption.mirrored { (Some(0.0), None) } else { (None, Some(0.0)) };
    let bar = no_transition(row().key(BUTTONS_KEY).dir(crate::Direction::Ltr).pin(left, Some(0.0), right, None)).gap(snap(ROUND_GAP));
    let bar = if caption.mirrored { bar.pl(snap(ROUND_PAD)) } else { bar.pr(snap(ROUND_PAD)) };
    bar.children(cells)
}

fn round_button(caption: &Caption, button: CaptionButton, symbol: Color, d: f32, scales: (f32, f32)) -> El {
    let enabled = caption.enabled(button);
    let wash = |alpha: f32| symbol.alpha(symbol.a * alpha);
    let ink = if enabled { symbol } else { wash(DISABLED_ALPHA) };
    let e = button_el(caption, button).size(d, d).radius(d / 2.0).fill(wash(ROUND_ALPHA))
        .child(symbol_el(button, caption.maximized, ink, (d, d), scales));
    if enabled {
        acting(
            e.hover_fill(wash(ROUND_HOVER_ALPHA))
                .press_fill(wash(ROUND_PRESSED_ALPHA))
                .hover_motion(ROUND_MOTION, ROUND_MOTION)
                .press_motion(ROUND_MOTION, ROUND_MOTION),
            button,
        )
    } else {
        e
    }
}

/// A caption button's element, keyed and named for assistive technology: the same on both frames.
fn button_el(caption: &Caption, button: CaptionButton) -> El {
    let (key, label) = match button {
        CaptionButton::Minimize => ("rune-caption-minimize", caption_label(crate::Label::Minimize)),
        CaptionButton::Maximize if caption.maximized => ("rune-caption-maximize", caption_label(crate::Label::Restore)),
        CaptionButton::Maximize => ("rune-caption-maximize", caption_label(crate::Label::Maximize)),
        CaptionButton::Close => ("rune-caption-close", caption_label(crate::Label::Close)),
    };
    el().key(key).role("button").label(label).focusable(false).disabled(!caption.enabled(button))
}

/// `e`, doing what `button` does to its window when it is pressed or invoked.
fn acting(mut e: El, button: CaptionButton) -> El {
    e.handlers.on_press = Some(Rc::new(move |_, tx: &mut crate::Tx| match button {
        CaptionButton::Minimize => tx.minimize(),
        CaptionButton::Maximize => tx.toggle_maximized(),
        CaptionButton::Close => tx.request_user_close(),
    }));
    e
}

/// Resolves a caption button's accessible name through [`crate::set_labels`], falling back to
/// English if the app returns `None` or a blank string so the button never becomes unnamed in
/// assistive technology.
fn caption_label(label: crate::Label<'_>) -> String {
    crate::labels::named(label)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crate::labels::english(label))
}

/// The symbol, laid out in device pixels so its strokes land on whole pixels: `scale` is device
/// pixels per view point, `window` per window point, which sizes the glyph.
///
/// Lean builds outside Windows with `desktop-shell`, `headless`, and tests emit flat `el()` /
/// `text()` primitives via `symbol_el_flat` so `titlebar::frame` never constructs a `Shape`
/// (keeping `USED_VECTOR` unlatched so LTO can strip `VectorHooks`).
fn symbol_el(button: CaptionButton, maximized: bool, ink: Color, (w, h): (f32, f32), (scale, window): (f32, f32)) -> El {
    #[cfg(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless", test))]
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
                Shape::new().stroke_with(rounded([s / 2.0, s / 2.0, g - s / 2.0, g - s / 2.0], [r; 4], pt), true, s * pt, LineCap::Round, ink)
            }
            CaptionButton::Close => {
                let scaled = |p: [f32; 2]| [p[0] * pt, p[1] * pt];
                Shape::new()
                    .line(scaled([0.0, 0.0]), scaled([g, g]), s * pt * 1.05, LineCap::Butt, ink)
                    .line(scaled([g, 0.0]), scaled([0.0, g]), s * pt * 1.05, LineCap::Butt, ink)
            }
        };
        el().absolute(x * pt, y * pt).size(g * pt, g * pt).shape(shape).a11y_hidden()
    }
    #[cfg(not(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless", test)))]
    {
        symbol_el_flat(button, maximized, ink, (w, h), (scale, window))
    }
}

/// Flat `el()` / `text()` caption symbol with the same `g × g` device-pixel box as [`symbol_el`],
/// staying on upright rectangles and a centered `×` glyph with zero `Shape`, `.rotate()`, or
/// opacity modifiers so `USED_VECTOR` and `LAYER_EFFECTS_HOOK` remain unregistered.
#[cfg(any(not(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless")), test))]
fn symbol_el_flat(button: CaptionButton, maximized: bool, ink: Color, (w, h): (f32, f32), (scale, window): (f32, f32)) -> El {
    let g = (10.0 * window).round();
    let s = window.round().max(1.0);
    let (bw, bh) = ((w * scale).round(), (h * scale).round());
    let (x, y) = (((bw - g) / 2.0).floor(), ((bh - g) / 2.0).floor());
    let pt = 1.0 / scale;
    let container = el().absolute(x * pt, y * pt).size(g * pt, g * pt).a11y_hidden();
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
            let back_top = (top_w > 0.0)
                .then(|| el().absolute(sep * pt, 0.0).size(top_w * pt, s * pt).fill(ink));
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
                .font(crate::TextStyle::new(g * CLOSE_GLYPH_SCALE * pt, CLOSE_GLYPH_WEIGHT))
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
#[cfg(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless", test))]
fn restore(g: f32, s: f32, (scale, window): (f32, f32), ink: Color) -> Shape {
    let pt = 1.0 / scale;
    let sep = 2.0 * window;
    let r = (1.5 * window).floor();
    let half = s / 2.0;
    let front = [half, sep + half, g - sep - half, g - half];
    let behind = [front[0] + sep, front[1] - sep, front[2] + sep, front[3] - sep];
    // Only the part of the square behind that clears the front one: from its top-left corner
    // over the top and down the right side, stopping above the front square's top.
    let mut back = rounded(behind, [r, 2.0 * r, r, r], pt);
    let clear = |p: &[f32; 2]| p[1] < (front[1] - half) * pt || p[0] > (front[2] + half) * pt;
    back.retain(clear);
    Shape::new()
        .stroke_with(rounded(front, [r; 4], pt), true, s * pt, LineCap::Round, ink)
        .stroke_with(back, false, s * pt, LineCap::Round, ink)
}

/// A filled rectangle at pixel coordinates, as points.
#[cfg(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless", test))]
fn quad(x: f32, y: f32, w: f32, h: f32, pt: f32) -> Vec<[f32; 2]> {
    vec![[x * pt, y * pt], [(x + w) * pt, y * pt], [(x + w) * pt, (y + h) * pt], [x * pt, (y + h) * pt]]
}

/// The outline of the rectangle `[left, top, right, bottom]` (pixels) with corner radii
/// `[top-left, top-right, bottom-right, bottom-left]`, clockwise from the top-left corner's
/// start, as points.
#[cfg(any(all(target_os = "windows", feature = "desktop-shell"), feature = "headless", test))]
fn rounded([l, t, r, b]: [f32; 4], radii: [f32; 4], pt: f32) -> Vec<[f32; 2]> {
    let corners = [([l, t], radii[0], 180.0), ([r, t], radii[1], 270.0), ([r, b], radii[2], 0.0), ([l, b], radii[3], 90.0)];
    let cap: usize = corners.iter().map(|&(_, radius, _)| if radius > 0.0 { 5 } else { 1 }).sum();
    let mut out = Vec::with_capacity(cap);
    for &([x, y], radius, start) in &corners {
        let (dx, dy) = match start as i32 { 180 => (1.0, 1.0), 270 => (-1.0, 1.0), 0 => (-1.0, -1.0), _ => (1.0, -1.0) };
        let centre = [x + dx * radius, y + dy * radius];
        let steps = if radius > 0.0 { 4 } else { 0 };
        for i in 0..=steps {
            let a = (start + 90.0 * i as f32 / steps.max(1) as f32).to_radians();
            let (sin, cos) = a.sin_cos();
            out.push([(centre[0] + radius * cos) * pt, (centre[1] + radius * sin) * pt]);
        }
    }
    out
}

#[cfg(test)]
#[path = "caption_tests.rs"]
mod tests;
