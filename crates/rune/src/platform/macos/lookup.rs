//! Native macOS Look Up presentation (`-[NSView showDefinitionForAttributedString:atPoint:]`).
//!
//! Invoked when AppKit delivers `quickLookWithEvent:` (three-finger tap, Force Click, or
//! AppKit-routed `Ctrl+Cmd+D`) on `WinitView`, or when an unhandled `Ctrl+Cmd+D` key event falls
//! through to Rune's keyboard fallback.

#![allow(unsafe_code)]

use std::cell::Cell;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, msg_send};
use objc2_app_kit::{NSFont, NSFontAttributeName, NSView};
use objc2_foundation::{NSAttributedString, NSAttributedStringKey, NSDictionary, NSPoint, NSString};

thread_local! {
    /// Pending unhandled `Ctrl+Cmd+D` lookup request for a specific window, consumed once by the
    /// window host on the main thread.
    static KEYBOARD_LOOKUP: Cell<Option<winit::window::WindowId>> = const { Cell::new(None) };
}

/// Converts a top-down logical window baseline point `[x, y]` into AppKit `NSView` coordinates
/// for `-[NSView showDefinitionForAttributedString:atPoint:]`.
///
/// Flipped views (such as `WinitView`, where `isFlipped == YES`) use top-down coordinates directly;
/// unflipped views invert `y` against `bounds_size.1` (`height - y`). Non-finite coordinates
/// sanitize to `0.0`.
pub(crate) fn view_baseline_point(
    top_down_pt: [f64; 2],
    bounds_size: (f64, f64),
    is_flipped: bool,
) -> [f64; 2] {
    let x = if top_down_pt[0].is_finite() { top_down_pt[0] } else { 0.0 };
    let y_top = if top_down_pt[1].is_finite() { top_down_pt[1] } else { 0.0 };
    let height = if bounds_size.1.is_finite() && bounds_size.1 > 0.0 {
        bounds_size.1
    } else {
        0.0
    };
    let y = if is_flipped { y_top } else { height - y_top };
    [x, y]
}

/// Sanitizes a logical font size (in points) for `NSFont::systemFontOfSize:`. Returns `0.0` for
/// non-finite or non-positive values so AppKit uses its standard system font size.
pub(crate) fn effective_font_size(font_size: f32) -> f64 {
    if font_size.is_finite() && font_size > 0.0 {
        f64::from(font_size)
    } else {
        0.0
    }
}

/// Whether `ev` is macOS's Look Up keyboard shortcut (`Ctrl+Cmd+D` without Shift or Option).
pub(crate) fn is_lookup_chord(ev: &crate::KeyEvent) -> bool {
    let m = ev.mods;
    let is_d = matches!(ev.key, crate::Key::Command('d' | 'D'))
        || matches!(&ev.key, crate::Key::Text(s) if s.eq_ignore_ascii_case("d"));
    is_d && m.ctrl && m.cmd && !m.shift && !m.alt
}

/// Records an unhandled `Ctrl+Cmd+D` keyboard Look Up request for `window_id`.
pub(crate) fn request_keyboard_lookup(window_id: winit::window::WindowId) {
    KEYBOARD_LOOKUP.set(Some(window_id));
}

/// Consumes a pending unhandled `Ctrl+Cmd+D` keyboard Look Up request for `window_id`.
pub(crate) fn take_keyboard_lookup(window_id: winit::window::WindowId) -> bool {
    match KEYBOARD_LOOKUP.get() {
        Some(id) if id == window_id => {
            KEYBOARD_LOOKUP.set(None);
            true
        }
        _ => false,
    }
}

/// Current pointer position in `window`'s top-down logical content-view points, or `None` off the
/// main thread, when `window` has no native `NSView`/`NSWindow`, or when the pointer lies outside
/// the view's bounds.
pub(crate) fn pointer_in_window(window: &winit::window::Window) -> Option<(f64, f64)> {
    let _mtm = MainThreadMarker::new()?;
    let view = crate::platform::macos::content_view(window)?;
    let ns_window = view.window()?;
    let win_pt = ns_window.mouseLocationOutsideOfEventStream();
    let view_pt = view.convertPoint_fromView(win_pt, None);
    let bounds = view.bounds();
    let y = if view.isFlipped() {
        view_pt.y
    } else {
        bounds.size.height - view_pt.y
    };
    if !view_pt.x.is_finite()
        || !y.is_finite()
        || view_pt.x < 0.0
        || y < 0.0
        || view_pt.x > bounds.size.width
        || y > bounds.size.height
    {
        return None;
    }
    Some((view_pt.x, y))
}

pub(super) fn build_attributed_word(word: &str, font_size: f32) -> Retained<NSAttributedString> {
    let size = effective_font_size(font_size);
    let font = NSFont::systemFontOfSize(size);
    let font_obj: &AnyObject = &font;
    // SAFETY: `NSFontAttributeName` is an immutable static AppKit attribute-key constant, and
    // `font` is a live `NSFont` matching its documented value type.
    let attrs = unsafe {
        NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(
            &[NSFontAttributeName],
            &[font_obj],
        )
    };
    let string = NSString::from_str(word);
    // SAFETY: `NSAttributedString::alloc()` returns a freshly allocated instance, `string` is a
    // live `NSString`, and `attrs` maps `NSFontAttributeName` to a live `NSFont`.
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &string,
            Some(&attrs),
        )
    }
}

/// Presents the native macOS Look Up dictionary popover on `window`'s content view for `word` at
/// top-down logical window baseline point `baseline_origin_pt` with `font_size` points.
///
/// No-ops off the main thread, for empty words, non-finite coordinates, or windows without a
/// native `NSView`.
pub(crate) fn show_definition(
    window: &winit::window::Window,
    word: &str,
    baseline_origin_pt: [f64; 2],
    font_size: f32,
) {
    if word.is_empty()
        || !baseline_origin_pt[0].is_finite()
        || !baseline_origin_pt[1].is_finite()
    {
        return;
    }
    if MainThreadMarker::new().is_none() {
        return;
    }
    let Some(view) = crate::platform::macos::content_view(window) else {
        return;
    };
    show_definition_in_view(&view, word, baseline_origin_pt, font_size);
}

/// Schedules native macOS Look Up presentation on the next main-runloop turn via
/// [`crate::platform::macos::run_later`] so any closing `NSMenu` tracking loop fully unwinds
/// first. Re-checks that the view still belongs to a visible `NSWindow` before presenting.
pub(crate) fn show_definition_deferred(
    window: &winit::window::Window,
    request: crate::LookUpRequest,
) {
    let Some(term) = crate::look_up::sanitize_term(request.term()) else {
        return;
    };
    if MainThreadMarker::new().is_none() {
        return;
    }
    let Some(view) = crate::platform::macos::content_view(window) else {
        return;
    };
    let rect = request.rect();
    crate::platform::macos::run_later("look up", move || {
        if MainThreadMarker::new().is_none() {
            return;
        }
        if view.window().filter(|w| w.isVisible()).is_none() {
            return;
        }
        let (baseline, font_size) = match rect {
            Some(r) => crate::look_up::macos_placement(r),
            None => {
                let bounds = view.bounds();
                ([bounds.size.width * 0.5, bounds.size.height * 0.5], 0.0)
            }
        };
        show_definition_in_view(&view, &term, baseline, font_size);
    });
}

fn show_definition_in_view(
    view: &NSView,
    word: &str,
    baseline_origin_pt: [f64; 2],
    font_size: f32,
) {
    autoreleasepool(|_| {
        let attributed = build_attributed_word(word, font_size);
        let bounds = view.bounds();
        let is_flipped = view.isFlipped();
        let [x, y] = view_baseline_point(
            baseline_origin_pt,
            (bounds.size.width, bounds.size.height),
            is_flipped,
        );
        let point = NSPoint::new(x, y);
        // SAFETY: Called on the AppKit main thread (`MainThreadMarker` verified by caller);
        // `view` is a live `NSView`, `attributed` is a live `NSAttributedString`, and
        // `-[NSView showDefinitionForAttributedString:atPoint:]` takes
        // `(NSAttributedString *, NSPoint)` and returns `void`.
        unsafe {
            let _: () = msg_send![
                view,
                showDefinitionForAttributedString: &*attributed,
                atPoint: point
            ];
        }
    });
}

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod tests;