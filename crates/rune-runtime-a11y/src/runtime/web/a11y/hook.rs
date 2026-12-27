//! Lazy `HookSlot` dispatch for the browser `[data-rune-a11y]` DOM mirror build and patch path.
//!
//! In default builds, the browser shell calls [`register_mirror_hooks`] eagerly on mount. Under
//! `web-a11y-split` paired with `--cfg rune_wasm_split` on `wasm32-unknown-unknown`, the slot
//! stays empty until the `rune-a11y-mirror` chunk loads after the first `runepresent` (or sooner
//! on assistive-tech demand), keeping mirror tree building, diffing, and patch JSON serialization
//! out of `main` while `WebImeTarget`, hidden text proxies, and focus remain in `main`.
#![forbid(unsafe_code)]
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use rune_runtime::runtime::hooks::HookSlot;

use super::sync::WebA11ySyncCoreExt;
use super::{A11yMirror, RuntimeCore, WebA11yCoreExt};

/// Function-pointer table for the web accessibility DOM mirror's build, diff, and JSON paths.
#[doc(hidden)]
pub struct WebA11yMirrorHooks {
    #[doc(hidden)]
    pub patch: for<'a> fn(&RuntimeCore, &'a mut A11yMirror) -> Option<&'a str>,
    #[doc(hidden)]
    pub a11y_json: fn(&RuntimeCore) -> String,
}

static MIRROR_HOOKS: HookSlot<WebA11yMirrorHooks> = HookSlot::new();

/// Registers the concrete mirror build/patch and `a11y_json` functions once.
#[doc(hidden)]
pub fn register_mirror_hooks() {
    MIRROR_HOOKS.register(WebA11yMirrorHooks {
        patch: <RuntimeCore as WebA11ySyncCoreExt>::web_a11y_patch,
        a11y_json: <RuntimeCore as WebA11yCoreExt>::a11y_json,
    });
}

/// Returns `true` once [`register_mirror_hooks`] has populated the mirror hook slot.
#[inline]
#[doc(hidden)]
pub fn is_mirror_registered() -> bool {
    MIRROR_HOOKS.get().is_some()
}

/// Dispatches an incremental mirror patch through the registered hook slot.
///
/// Returns `None` when the mirror hook has not been registered yet (for example, while the lazy
/// `rune-a11y-mirror` split chunk is still loading), `Some(None)` when the mirror is already up to
/// date, and `Some(Some(json))` when a new patch should be sent to the browser bridge.
#[inline]
#[doc(hidden)]
pub fn dispatch_patch<'a>(
    rt: &RuntimeCore,
    mirror: &'a mut A11yMirror,
) -> Option<Option<&'a str>> {
    let hooks = MIRROR_HOOKS.get()?;
    Some((hooks.patch)(rt, mirror))
}

/// Dispatches `Runtime::a11y_json` through the registered hook slot, returning `"[]"` while the
/// split mirror chunk has not yet been loaded.
#[inline]
#[doc(hidden)]
pub fn dispatch_a11y_json(rt: &RuntimeCore) -> String {
    match MIRROR_HOOKS.get() {
        Some(hooks) => (hooks.a11y_json)(rt),
        None => String::from("[]"),
    }
}
