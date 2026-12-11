//! Web App Badging API backend (`navigator.setAppBadge` / `navigator.clearAppBadge`) for
//! [`crate::taskbar::set_app_badge`].

#![forbid(unsafe_code)]

use crate::taskbar::AppBadgeError;

/// Browser Badging API operation resolved from a [`crate::taskbar::set_app_badge`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BadgeOp {
    /// Calls `navigator.setAppBadge(count)` for a positive unread count (`count > 0`).
    Set(u32),
    /// Calls `navigator.clearAppBadge()` for `None` or `Some(0)`.
    Clear,
}

impl BadgeOp {
    /// Maps an optional app-wide badge count to the browser Badging API call.
    pub(crate) const fn from_count(count: Option<u32>) -> Self {
        match count {
            Some(n) if n > 0 => Self::Set(n),
            None | Some(0) => Self::Clear,
        }
    }

    /// Name of the `navigator` method implementing this operation.
    pub(crate) const fn method_name(self) -> &'static str {
        match self {
            Self::Set(_) => "setAppBadge",
            Self::Clear => "clearAppBadge",
        }
    }
}

/// Dispatches `count` through feature-detected browser Badging hooks, returning
/// [`AppBadgeError::Unsupported`] whenever `navigator` or the required method is absent or throws
/// synchronously.
pub(crate) fn apply_badge_op(
    count: Option<u32>,
    has_navigator: bool,
    has_set_app_badge: bool,
    has_clear_app_badge: bool,
    invoke: impl FnOnce(BadgeOp) -> bool,
) -> Result<(), AppBadgeError> {
    if !has_navigator {
        return Err(AppBadgeError::Unsupported);
    }
    let op = BadgeOp::from_count(count);
    let supported = match op {
        BadgeOp::Set(_) => has_set_app_badge,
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
mod runtime {
    use super::{BadgeOp, apply_badge_op};
    use crate::taskbar::AppBadgeError;
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::{JsFuture, spawn_local};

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

    pub(super) fn set_app_badge(count: Option<u32>) -> Result<(), AppBadgeError> {
        let navigator = Reflect::get(&js_sys::global(), &JsValue::from_str("navigator"))
            .ok()
            .filter(|v| !v.is_null() && !v.is_undefined() && v.is_object());
        let op = BadgeOp::from_count(count);
        let method = navigator
            .as_ref()
            .and_then(|nav| lookup_method(nav, op.method_name()));
        let (has_set, has_clear) = match op {
            BadgeOp::Set(_) => (method.is_some(), false),
            BadgeOp::Clear => (false, method.is_some()),
        };

        apply_badge_op(count, navigator.is_some(), has_set, has_clear, |resolved| {
            let (Some(nav), Some(func)) = (navigator.as_ref(), method.as_ref()) else {
                return false;
            };
            let result = match resolved {
                BadgeOp::Set(n) => func.call1(nav, &JsValue::from(n)),
                BadgeOp::Clear => func.call0(nav),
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
pub(crate) fn set_app_badge(count: Option<u32>) -> Result<(), AppBadgeError> {
    runtime::set_app_badge(count)
}

#[cfg(test)]
#[path = "web_tests.rs"]
mod tests;
