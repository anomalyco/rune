//! The Windows caption buttons as elements, drawn as Electron's `titleBarOverlay` draws them
//! (Chromium's Windows 11 icon painter): a 10 px symbol with a stroke of one device pixel,
//! hover and press washes of the symbol colour, and a red close button.
//!
//! A Linux frame's buttons (`Caption::layout`) are GNOME's instead: the same symbols on
//! round washes of the symbol colour, which the pointer presses as it does any element. Its
//! resize edges are elements too (`edges`).

#![forbid(unsafe_code)]

mod buttons;
mod symbols;

use crate::Titlebar;
use crate::el::{el, row, text};
use crate::{Color, El, ResizeEdge};

use super::{Caption, linux};

pub use buttons::{acting, button_el};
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
pub use symbols::symbol_el_flat;
pub use symbols::{symbol_el, uses_vector_symbols};

/// A round button's circle, in points: libadwaita's window controls.
pub const ROUND_CIRCLE: f32 = 24.0;
/// The room a round button takes of the row: its circle and 5 points either side.
const ROUND_CELL: f32 = 34.0;
/// Points between two round buttons' cells.
const ROUND_GAP: f32 = 3.0;
/// Points between the row of round buttons and the window's edge.
const ROUND_PAD: f32 = 7.0;

/// Compact GPU system headerbar fill in linear sRGB (dark `#282828`, light `#EBEBEB`).
const SYSTEM_BAR_DARK: Color = Color {
    r: 0.021_2,
    g: 0.021_2,
    b: 0.021_2,
    a: 1.0,
};
const SYSTEM_BAR_LIGHT: Color = Color {
    r: 0.830_8,
    g: 0.830_8,
    b: 0.830_8,
    a: 1.0,
};
/// Bottom hairline divider and title text alpha over the system headerbar.
const SYSTEM_BAR_BORDER_ALPHA: f32 = 0.12;
const SYSTEM_BAR_TITLE_ALPHA: f32 = 0.92;
/// Inactive (backdrop) alpha for the system headerbar title and window controls, matching GNOME.
const SYSTEM_BAR_UNFOCUSED_ALPHA: f32 = 0.50;
const SYSTEM_BAR_TITLE_SIZE: f32 = 13.0;
const SYSTEM_BAR_TITLE_WEIGHT: f32 = 600.0;
const SYSTEM_BAR_TITLE_PAD: f32 = 12.0;

/// Installs [`crate::Transition::none`] without calling `El::transition`, so window chrome does
/// not register `LAYER_EFFECTS_HOOK` solely to suppress mount/unmount fades.
#[inline]
pub fn no_transition(mut e: El) -> El {
    e.cold.set_transition(crate::Transition::none());
    e
}

/// Snapped height, in view points, of Rune's compact GPU system headerbar at backing
/// `window_scale` and `zoom`, shared between `FRAME_KEY` padding and `Cx::window_size`.
pub fn system_bar_height(height: f32, window_scale: f32, zoom: f32) -> f32 {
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
    if n == 0 {
        return 0.0;
    }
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
pub fn frame(
    root: El,
    caption: &Caption,
    title: Option<&str>,
    dark: bool,
    symbol: Color,
    (scale, zoom): (f32, f32),
    fit_height: bool,
) -> El {
    let root = if fit_height {
        root.w_full()
    } else {
        root.w_full().h_full()
    };
    let shown = !caption.buttons().is_empty();
    let show_bar = caption.system_bar && !caption.hidden;
    let window = scale / zoom;
    let bar_h = system_bar_height(caption.height, window, zoom);
    let csd_radius = if caption.csd_radius > 0.0 {
        caption.csd_radius / zoom
    } else {
        0.0
    };
    let outer = no_transition(el().key(FRAME_KEY));
    let outer = if show_bar { outer.pt(bar_h) } else { outer };
    outer
        .child(root)
        .children(
            show_bar.then(|| system_headerbar(caption, title, dark, symbol, bar_h, (scale, zoom))),
        )
        .children(
            caption
                .edges
                .any()
                .then(|| edges(EDGES_KEY, zoom, caption.edges)),
        )
        .children(shown.then(|| {
            let button_symbol = if show_bar && !caption.focused {
                symbol.alpha(symbol.a * SYSTEM_BAR_UNFOCUSED_ALPHA)
            } else {
                symbol
            };
            buttons::buttons(caption, button_symbol, scale, zoom)
        }))
        .children((csd_radius > 0.0).then(|| csd_border(csd_radius, symbol, zoom)))
}

/// Wraps the view's root in [`FRAME_KEY`] with interior resize bands ([`SERVER_EDGES_KEY`]) over
/// it for Wayland `DecorationMode::Server` windows. Keeping the frame when `sides` is empty
/// (for example in full screen or maximized) keeps the view's element paths stable. Unlike
/// [`EDGES_KEY`], [`SERVER_EDGES_KEY`] stays outside `ModalScope` so a press on an edge while
/// a modal is open dismisses the modal instead of resizing.
pub fn resize_edges_frame(root: El, sides: linux::Sides, zoom: f32, fit_height: bool) -> El {
    let root = if fit_height {
        root.w_full()
    } else {
        root.w_full().h_full()
    };
    no_transition(el().key(FRAME_KEY))
        .child(root)
        .children(sides.any().then(|| edges(SERVER_EDGES_KEY, zoom, sides)))
}

/// The frame `frame` puts around the view's root.
pub const FRAME_KEY: &str = "rune-frame";
/// Rune's compact GPU system headerbar strip in it (default SSD-less Wayland windows).
pub const HEADERBAR_KEY: &str = "rune-headerbar";
/// The row of caption buttons in it.
pub const BUTTONS_KEY: &str = "rune-caption";
/// A Linux own-frame's resize edges in it (kept in `ModalScope`).
pub const EDGES_KEY: &str = "rune-frame-edges";
/// Interior resize bands for Wayland `DecorationMode::Server` (kept outside `ModalScope`).
pub const SERVER_EDGES_KEY: &str = "rune-resize-edges";
/// The 1 pt perimeter hairline border ring around a floating Linux/Wayland CSD window.
pub const BORDER_KEY: &str = "rune-frame-border";

/// Subtle 1 pt perimeter hairline ring around a floating Linux/Wayland own-frame window so its
/// rounded contour separates cleanly from overlapping windows on compositors without shadows.
pub fn csd_border(csd_radius: f32, symbol: Color, zoom: f32) -> El {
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
pub fn edges(key: &'static str, zoom: f32, sides: linux::Sides) -> El {
    use ResizeEdge::{East, North, NorthEast, NorthWest, South, SouthEast, SouthWest, West};
    // Window points, drawn in the view's.
    let (e, c) = (linux::EDGE / zoom, linux::CORNER / zoom);
    let near = Some(0.0);
    let band = |key: &'static str,
                edge: ResizeEdge,
                [left, top, right, bottom]: [Option<f32>; 4],
                (w, h): (Option<f32>, Option<f32>)| {
        let part = el()
            .key(key)
            .pin(left, top, right, bottom)
            .window_resize(edge)
            .a11y_hidden();
        let part = if let Some(w) = w { part.w(w) } else { part };
        if let Some(h) = h { part.h(h) } else { part }
    };
    // A corner is two arms, one along each of its sides.
    let arms = |x: &'static str, y: &'static str, edge: ResizeEdge, at: [Option<f32>; 4]| {
        [
            band(x, edge, at, (Some(c), Some(e))),
            band(y, edge, at, (Some(e), Some(c))),
        ]
    };
    let (nw, ne) = (sides.top && sides.left, sides.top && sides.right);
    let (sw, se) = (sides.bottom && sides.left, sides.bottom && sides.right);
    // A side's band stops short of a corner that has arms.
    let inset = |corner: bool| Some(if corner { c } else { 0.0 });
    let mut parts = Vec::with_capacity(12);
    if sides.top {
        parts.push(band(
            "n",
            North,
            [inset(nw), near, inset(ne), None],
            (None, Some(e)),
        ));
    }
    if sides.bottom {
        parts.push(band(
            "s",
            South,
            [inset(sw), None, inset(se), near],
            (None, Some(e)),
        ));
    }
    if sides.left {
        parts.push(band(
            "w",
            West,
            [near, inset(nw), None, inset(sw)],
            (Some(e), None),
        ));
    }
    if sides.right {
        parts.push(band(
            "e",
            East,
            [None, inset(ne), near, inset(se)],
            (Some(e), None),
        ));
    }
    if nw {
        parts.extend(arms("nw-x", "nw-y", NorthWest, [near, near, None, None]));
    }
    if ne {
        parts.extend(arms("ne-x", "ne-y", NorthEast, [None, near, near, None]));
    }
    if sw {
        parts.extend(arms("sw-x", "sw-y", SouthWest, [near, None, None, near]));
    }
    if se {
        parts.extend(arms("se-x", "se-y", SouthEast, [None, None, near, near]));
    }
    no_transition(
        el().key(key)
            .dir(crate::Direction::Ltr)
            .pin(near, near, near, near),
    )
    .children(parts)
}

/// Rune's compact 36 pt GPU system headerbar strip for default Wayland windows on compositors
/// without server-side decorations: draggable titlebar fill, centered truncated window title
/// clear of the button cluster, and a 1-device-pixel bottom hairline.
pub fn system_headerbar(
    caption: &Caption,
    title: Option<&str>,
    dark: bool,
    symbol: Color,
    bar_h: f32,
    (scale, zoom): (f32, f32),
) -> El {
    let window = scale / zoom;
    let bg = if dark {
        SYSTEM_BAR_DARK
    } else {
        SYSTEM_BAR_LIGHT
    };
    let border = symbol.alpha(symbol.a * SYSTEM_BAR_BORDER_ALPHA);
    let inset_x = (caption.width(window) / zoom) + SYSTEM_BAR_TITLE_PAD / zoom;
    let title_el = title.filter(|t| !t.is_empty()).map(|t| {
        text(t)
            .key("rune-headerbar-title")
            .font(crate::TextStyle::new(
                SYSTEM_BAR_TITLE_SIZE / zoom,
                SYSTEM_BAR_TITLE_WEIGHT,
            ))
            .color(symbol.alpha(
                symbol.a
                    * if caption.focused {
                        SYSTEM_BAR_TITLE_ALPHA
                    } else {
                        SYSTEM_BAR_UNFOCUSED_ALPHA
                    },
            ))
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
