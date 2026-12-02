//! UIKit `UIView.tintColor` reader and `tintColorDidChange` handler for `RuneView`.

#![allow(unsafe_code)]

use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::CGFloat;

use crate::{Color, SystemAccent};

use super::super::insets::{UI_USER_INTERFACE_STYLE_DARK, UI_USER_INTERFACE_STYLE_LIGHT};
use super::super::machine::Event;
use super::super::tint;
use super::{retain_live_view, step_view_retained};

unsafe fn resolve_color_for_style(color: *mut AnyObject, style: isize) -> Option<Color> {
    if color.is_null() {
        return None;
    }
    // SAFETY: `UITraitCollection` and `UIColor` are standard UIKit classes queried on the main thread.
    let resolved: *mut AnyObject = unsafe {
        let has_resolve: bool =
            msg_send![color, respondsToSelector: sel!(resolvedColorWithTraitCollection:)];
        if has_resolve
            && let Some(tc_cls) = AnyClass::get(c"UITraitCollection")
        {
            let tc: *mut AnyObject = msg_send![tc_cls, traitCollectionWithUserInterfaceStyle: style];
            if !tc.is_null() {
                let out: *mut AnyObject = msg_send![color, resolvedColorWithTraitCollection: tc];
                if !out.is_null() { out } else { color }
            } else {
                color
            }
        } else {
            color
        }
    };

    let mut r: CGFloat = 0.0;
    let mut g: CGFloat = 0.0;
    let mut b: CGFloat = 0.0;
    let mut a: CGFloat = 0.0;
    // SAFETY: `getRed:green:blue:alpha:` writes four `CGFloat`s into valid stack locals.
    let ok: Bool = unsafe {
        msg_send![
            resolved,
            getRed: &mut r as *mut CGFloat,
            green: &mut g as *mut CGFloat,
            blue: &mut b as *mut CGFloat,
            alpha: &mut a as *mut CGFloat
        ]
    };
    if ok.as_bool() {
        return tint::color_from_srgb_rgba(r as f64, g as f64, b as f64, a as f64);
    }

    let mut white: CGFloat = 0.0;
    let mut alpha: CGFloat = 0.0;
    // SAFETY: `getWhite:alpha:` writes two `CGFloat`s into valid stack locals for monochrome colors.
    let ok_white: Bool = unsafe {
        msg_send![
            resolved,
            getWhite: &mut white as *mut CGFloat,
            alpha: &mut alpha as *mut CGFloat
        ]
    };
    if ok_white.as_bool() {
        return tint::color_from_white_alpha(white as f64, alpha as f64);
    }
    None
}

/// Resolves `view.tintColor` (falling back to `UIColor.systemBlueColor`) in both light and dark
/// UIKit traits into a Rune [`SystemAccent`].
pub(super) unsafe fn read_view_accent(view: &AnyObject) -> SystemAccent {
    // SAFETY: `UIView.tintColor` and `UIColor.systemBlueColor` are standard main-thread queries.
    let color: *mut AnyObject = unsafe {
        let view_tint: *mut AnyObject = msg_send![view, tintColor];
        if !view_tint.is_null() {
            view_tint
        } else if let Some(color_cls) = AnyClass::get(c"UIColor") {
            msg_send![color_cls, systemBlueColor]
        } else {
            std::ptr::null_mut()
        }
    };
    let light = unsafe { resolve_color_for_style(color, UI_USER_INTERFACE_STYLE_LIGHT) };
    let dark = unsafe { resolve_color_for_style(color, UI_USER_INTERFACE_STYLE_DARK) };
    tint::system_accent_from_pair(light, dark).unwrap_or(SystemAccent::DEFAULT)
}

/// `UIView -tintColorDidChange` override registered on `RuneView`.
pub(super) extern "C" fn tint_color_did_change(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let keep_alive = unsafe { retain_live_view(this) };
    // SAFETY: UIKit delivers `tintColorDidChange` on the main thread with a live `RuneView *`.
    unsafe {
        if let Some(superclass) = AnyClass::get(c"UIView") {
            let _: () = msg_send![super(&*this, superclass), tintColorDidChange];
        }
        let Some(view) = keep_alive else {
            return;
        };
        let accent = read_view_accent(&*view);
        step_view_retained(&view, Event::TintChanged(accent));
    }
}