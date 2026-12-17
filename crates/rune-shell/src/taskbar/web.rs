//! Web App Badging API backend (`navigator.setAppBadge` / `navigator.clearAppBadge`) for
//! [`crate::taskbar::set_badge`] and [`crate::taskbar::set_app_badge`].

#![forbid(unsafe_code)]

use crate::taskbar::{AppBadge, AppBadgeError};

/// Browser Badging API operation resolved from a [`crate::taskbar::set_badge`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum BadgeOp {
    /// Calls `navigator.setAppBadge(count)` for a positive unread count (`count > 0`).
    SetCount(u32),
    /// Calls 0-argument `navigator.setAppBadge()` for an unnumbered flag/dot badge.
    SetDot,
    /// Calls `navigator.clearAppBadge()` for `None` or `Some(AppBadge::Count(0))`.
    Clear,
}

impl BadgeOp {
    /// Maps an optional app-wide [`AppBadge`] to the browser Badging API call.
    #[doc(hidden)] pub const fn from_badge(badge: Option<AppBadge>) -> Self {
        match badge {
            None | Some(AppBadge::Count(0)) => Self::Clear,
            Some(AppBadge::Count(n)) => Self::SetCount(n),
            Some(AppBadge::Dot) => Self::SetDot,
        }
    }

    /// Name of the `navigator` method implementing this operation.
    #[doc(hidden)] pub const fn method_name(self) -> &'static str {
        match self {
            Self::SetCount(_) | Self::SetDot => "setAppBadge",
            Self::Clear => "clearAppBadge",
        }
    }
}

/// Dispatches `badge` through feature-detected browser Badging hooks, returning
/// [`AppBadgeError::Unsupported`] whenever `navigator` or the required method is absent or throws
/// synchronously.
#[doc(hidden)] pub fn apply_badge_op(
    badge: Option<AppBadge>,
    has_navigator: bool,
    has_set_app_badge: bool,
    has_clear_app_badge: bool,
    invoke: impl FnOnce(BadgeOp) -> bool,
) -> Result<(), AppBadgeError> {
    if !has_navigator {
        return Err(AppBadgeError::Unsupported);
    }
    let op = BadgeOp::from_badge(badge);
    let supported = match op {
        BadgeOp::SetCount(_) | BadgeOp::SetDot => has_set_app_badge,
        BadgeOp::Clear => has_clear_app_badge,
    };
    if !supported {
        return Err(AppBadgeError::Unsupported);
    }
    if invoke(op) {
        Ok(())
    } else {
        Err(AppBadgeError::Unsupported)
    }
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod runtime {
    use super::{BadgeOp, apply_badge_op};
    use crate::taskbar::{AppBadge, AppBadgeError};
    use js_sys::{Function, Promise, Reflect};
    use rune_core::web_promise::{JsFuture, spawn_local};
    use wasm_bindgen::{JsCast, JsValue};

    fn lookup_method(navigator: &JsValue, name: &str) -> Option<Function> {
        Reflect::get(navigator, &JsValue::from_str(name))
            .ok()
            .and_then(|v| v.dyn_into::<Function>().ok())
    }

    fn consume_promise(value: JsValue) {
        if let Ok(promise) = value.dyn_into::<Promise>() {
            // Attach a rejection consumer so a rejected Badging API promise (for example in a
            // cross-origin iframe) does not surface as an unhandled promise rejection.
            spawn_local(async move {
                JsFuture::from(promise).await.ok();
            });
        }
    }

    #[doc(hidden)] pub fn set_badge(badge: Option<AppBadge>) -> Result<(), AppBadgeError> {
        let navigator = Reflect::get(&js_sys::global(), &JsValue::from_str("navigator"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined() && v.is_object());
        let op = BadgeOp::from_badge(badge);
        let method = navigator
            .as_ref()
            .and_then(|nav| lookup_method(nav, op.method_name()));
        let (has_set, has_clear) = match op {
            BadgeOp::SetCount(_) | BadgeOp::SetDot => (method.is_some(), false),
            BadgeOp::Clear => (false, method.is_some()),
        };

        apply_badge_op(badge, navigator.is_some(), has_set, has_clear, |resolved| {
            let (Some(nav), Some(func)) = (navigator.as_ref(), method.as_ref()) else {
                return false;
            };
            let result = match resolved {
                BadgeOp::SetCount(n) => func.call1(nav, &JsValue::from(n)),
                // Both 0-arg `navigator.setAppBadge()` (flag/dot) and `clearAppBadge()` take no arguments.
                BadgeOp::SetDot | BadgeOp::Clear => func.call0(nav),
            };
            match result {
                Ok(value) => {
                    consume_promise(value);
                    true
                }
                Err(_) => false,
            }
        })
    }
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn set_badge(badge: Option<AppBadge>) -> Result<(), AppBadgeError> {
    runtime::set_badge(badge)
}
