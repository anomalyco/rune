//! Windows 11 and libadwaita-style round caption button rows for custom titlebar frames.

#![forbid(unsafe_code)]

use std::rc::Rc;

use crate::el::{el, row};
use crate::{Color, El};

#[cfg(any(target_os = "windows", feature = "headless", test))]
use super::super::CaptionState;
use super::super::{Caption, CaptionButton};
#[cfg(any(target_os = "windows", feature = "headless", test))]
use super::size;
use super::symbols::symbol_el;
use super::{BUTTONS_KEY, ROUND_CELL, ROUND_CIRCLE, ROUND_GAP, ROUND_PAD, no_transition};

/// The close button's hover fill, Windows' own red.
#[cfg(any(target_os = "windows", feature = "headless", test))]
const CLOSE_RED: Color = Color {
    r: 0.807_5,
    g: 0.005_8,
    b: 0.016_9,
    a: 1.0,
};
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

/// The buttons pinned to the frame's top-right corner (top-left mirrored), over everything the
/// view drew.
pub(super) fn buttons(caption: &Caption, symbol: Color, scale: f32, zoom: f32) -> El {
    if caption.layout.is_some() {
        return round_buttons(caption, symbol, scale, zoom);
    }
    #[cfg(any(target_os = "windows", feature = "headless", test))]
    {
        // Sized in window points at the window's scale, then drawn in the view's points.
        let window = scale / zoom;
        let (w, h) = size(caption.height, window);
        let (w, h) = (w / zoom, h / zoom);
        // Mirrored, the row sits at the top-left with Close first (`Caption::rects`).
        let (left, right) = if caption.mirrored {
            (Some(0.0), None)
        } else {
            (None, Some(0.0))
        };
        let buttons: Vec<El> = caption
            .buttons()
            .iter()
            .map(|&button| caption_button(caption, button, symbol, (w, h), (scale, window)))
            .collect();
        let buttons = if caption.mirrored {
            buttons.into_iter().rev().collect()
        } else {
            buttons
        };
        no_transition(row().key(BUTTONS_KEY).dir(crate::Direction::Ltr).pin(
            left,
            Some(0.0),
            right,
            None,
        ))
        .children(buttons)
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
fn caption_button(
    caption: &Caption,
    button: CaptionButton,
    symbol: Color,
    (w, h): (f32, f32),
    scales: (f32, f32),
) -> El {
    let enabled = caption.enabled(button);
    if !enabled {
        let ink = symbol.alpha(symbol.a * DISABLED_ALPHA);
        return button_el(caption, button)
            .size(w, h)
            .child(symbol_el(button, caption.maximized, ink, (w, h), scales).key("symbol"));
    }
    let hovered_only = matches!(caption.state, CaptionState::Hovered(b) if b == button);
    let pressed_over =
        matches!(caption.state, CaptionState::Pressed { button: b, over: true } if b == button);
    let pressing = matches!(caption.state, CaptionState::Pressed { button: b, .. } if b == button);
    let (hover_fill, press_fill) = match button {
        CaptionButton::Close => (CLOSE_RED, CLOSE_RED.alpha(CLOSE_PRESSED_ALPHA)),
        _ => (
            symbol.alpha(symbol.a * HOVER_ALPHA),
            symbol.alpha(symbol.a * PRESSED_ALPHA),
        ),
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
            el().key("hover-wash")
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
        el().key("symbols")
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
    let cells: Vec<El> = caption
        .buttons()
        .iter()
        .map(|&button| {
            row()
                .key(round_cell_key(button))
                .size(cell, h)
                .center()
                .child(round_button(
                    caption,
                    button,
                    symbol,
                    d,
                    (scale, window),
                ))
        })
        .collect();
    let cells: Vec<El> = if caption.mirrored {
        cells.into_iter().rev().collect()
    } else {
        cells
    };
    let (left, right) = if caption.mirrored {
        (Some(0.0), None)
    } else {
        (None, Some(0.0))
    };
    let bar = no_transition(row().key(BUTTONS_KEY).dir(crate::Direction::Ltr).pin(
        left,
        Some(0.0),
        right,
        None,
    ))
    .gap(snap(ROUND_GAP));
    let bar = if caption.mirrored {
        bar.pl(snap(ROUND_PAD))
    } else {
        bar.pr(snap(ROUND_PAD))
    };
    bar.children(cells)
}

fn round_button(
    caption: &Caption,
    button: CaptionButton,
    symbol: Color,
    d: f32,
    scales: (f32, f32),
) -> El {
    let enabled = caption.enabled(button);
    let wash = |alpha: f32| symbol.alpha(symbol.a * alpha);
    let ink = if enabled {
        symbol
    } else {
        wash(DISABLED_ALPHA)
    };
    let e = button_el(caption, button)
        .size(d, d)
        .radius(d / 2.0)
        .fill(wash(ROUND_ALPHA))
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

/// Stable wrapper-cell key for a Linux round caption button so `ButtonLayout` updates (such as
/// shrinking from `[Minimize, Maximize, Close]` to `[Close]` or flipping sides) keep each
/// surviving button's element path and accessibility `NodeId` intact.
const fn round_cell_key(button: CaptionButton) -> &'static str {
    match button {
        CaptionButton::Minimize => "rune-caption-cell-minimize",
        CaptionButton::Maximize => "rune-caption-cell-maximize",
        CaptionButton::Close => "rune-caption-cell-close",
    }
}

/// A caption button's element, keyed and named for assistive technology: the same on both frames.
pub fn button_el(caption: &Caption, button: CaptionButton) -> El {
    let (key, label) = match button {
        CaptionButton::Minimize => (
            "rune-caption-minimize",
            caption_label(crate::Label::Minimize),
        ),
        CaptionButton::Maximize if caption.maximized => (
            "rune-caption-maximize",
            caption_label(crate::Label::Restore),
        ),
        CaptionButton::Maximize => (
            "rune-caption-maximize",
            caption_label(crate::Label::Maximize),
        ),
        CaptionButton::Close => ("rune-caption-close", caption_label(crate::Label::Close)),
    };
    el().key(key)
        .role("button")
        .label(label)
        .focusable(false)
        .disabled(!caption.enabled(button))
}

/// `e`, doing what `button` does to its window when it is pressed or invoked.
pub fn acting(mut e: El, button: CaptionButton) -> El {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_pods::titlebar::linux::{ButtonLayout, Sides, WindowState};

    const FLOATING: WindowState = WindowState {
        maximized: false,
        full_screen: false,
        resizable: true,
        minimizable: true,
        maximizable: true,
        tiled: Sides::NONE,
    };

    #[test]
    fn round_buttons_key_each_wrapper_cell_distinctly_across_layouts() {
        let full = Caption::own_frame(40.0, ButtonLayout::default(), FLOATING);
        let row_full = round_buttons(&full, Color::WHITE, 1.0, 1.0);
        let full_keys: Vec<(Option<&str>, Option<&str>)> = row_full
            .children
            .iter()
            .map(|cell| (cell.key.as_deref(), cell.children.first().and_then(|b| b.key.as_deref())))
            .collect();
        assert_eq!(
            full_keys,
            vec![
                (Some("rune-caption-cell-minimize"), Some("rune-caption-minimize")),
                (Some("rune-caption-cell-maximize"), Some("rune-caption-maximize")),
                (Some("rune-caption-cell-close"), Some("rune-caption-close")),
            ],
        );

        let close_only = Caption::own_frame(40.0, ButtonLayout::parse("appmenu:close"), FLOATING);
        let row_close = round_buttons(&close_only, Color::WHITE, 1.0, 1.0);
        let close_keys: Vec<(Option<&str>, Option<&str>)> = row_close
            .children
            .iter()
            .map(|cell| (cell.key.as_deref(), cell.children.first().and_then(|b| b.key.as_deref())))
            .collect();
        assert_eq!(
            close_keys,
            vec![(Some("rune-caption-cell-close"), Some("rune-caption-close"))],
        );
    }
}
