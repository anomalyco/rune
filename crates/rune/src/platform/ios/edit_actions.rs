//! Pure mapping between UIKit standard editing responder selectors (`copy:`, `cut:`, `paste:`,
//! `selectAll:`, `undo:`, `redo:`) and Rune's runtime [`EditAction`], plus `RuneView` responder
//! method registration.
//!
//! Selector mapping compiles on every target so action availability
//! (`canPerformAction:withSender:`) and copy/cut/paste/select-all/undo/redo dispatch are verified
//! on host targets without an iOS device or simulator.

#[cfg(any(target_os = "ios", test))]
pub(crate) use crate::runtime::EditAction;

/// Maps an Objective-C `UIResponderStandardEditActions` selector name to a Rune [`EditAction`].
///
/// Unrecognized selectors return `None` so `RuneView` delegates them to
/// `[super canPerformAction:withSender:]`.
#[inline]
#[cfg(any(target_os = "ios", test))]
pub(crate) fn from_selector_name(name: &str) -> Option<EditAction> {
    match name {
        "copy:" => Some(EditAction::Copy),
        "cut:" => Some(EditAction::Cut),
        "paste:" => Some(EditAction::Paste),
        "selectAll:" => Some(EditAction::SelectAll),
        "undo:" => Some(EditAction::Undo),
        "redo:" => Some(EditAction::Redo),
        _ => None,
    }
}

/// USB HID Keyboard/Keypad usage code for `V` (`0x19`).
#[cfg(any(target_os = "ios", test))]
const HID_KEYBOARD_V: isize = 0x19;

/// Whether `raw` is a pure `⌘V` hardware-keyboard chord (`UIKeyModifierCommand` without
/// Control, Option/Alt, or Shift, matching `'v'`/`'V'` or USB HID `0x19` on non-ASCII layouts)
/// that should pass through `[super pressesBegan:withEvent:]` so UIKit authenticates `paste:`
/// without showing the iOS 16+ "Allow Paste" alert.
#[cfg(any(target_os = "ios", test))]
#[inline]
pub(crate) fn is_pure_cmd_v(raw: &super::keys::RawUiKey) -> bool {
    use super::keys::{
        UI_KEY_MODIFIER_ALTERNATE, UI_KEY_MODIFIER_COMMAND, UI_KEY_MODIFIER_CONTROL,
        UI_KEY_MODIFIER_SHIFT,
    };
    let has_cmd = (raw.modifier_flags & UI_KEY_MODIFIER_COMMAND) != 0;
    let has_other = (raw.modifier_flags
        & (UI_KEY_MODIFIER_CONTROL | UI_KEY_MODIFIER_ALTERNATE | UI_KEY_MODIFIER_SHIFT))
        != 0;
    if !has_cmd || has_other {
        return false;
    }
    if !raw.characters_ignoring_modifiers.is_empty() {
        if raw.characters_ignoring_modifiers.eq_ignore_ascii_case("v") {
            return true;
        }
        if raw.characters_ignoring_modifiers.is_ascii() {
            return false;
        }
    }
    if raw.characters.eq_ignore_ascii_case("v") {
        return true;
    }
    raw.hid_usage == HID_KEYBOARD_V
}

/// Routes a UIKit responder `paste:` action into `rt`, resolving an open text `PopupMenu`
/// cleanly when `from_open_popup` is true so no stale popup lingers, or dismissing any stale text
/// popup and running `EditAction::Paste`.
#[cfg(test)]
pub(crate) fn perform_responder_paste_on<S: 'static>(
    rt: &mut crate::Runtime<S>,
    from_open_popup: bool,
) -> bool {
    if from_open_popup && rt.core().front_is_text_menu() {
        if rt.resolve_popup(Some("paste")).is_ok() {
            return true;
        }
        rt.resolve_popup(None).ok();
    } else if rt.core().front_is_text_menu() {
        rt.resolve_popup(None).ok();
    }
    rt.perform_edit_action(EditAction::Paste)
}

#[cfg(target_os = "ios")]
pub(crate) fn perform_responder_paste_erased(
    state: &mut dyn crate::platform::target_hooks::IosAppState,
    from_open_popup: bool,
) -> bool {
    let front_is_text_menu = state.core().is_some_and(|core| core.front_is_text_menu());
    if from_open_popup && front_is_text_menu {
        if state.resolve_popup(Some("paste")) {
            return true;
        }
        let _ = state.resolve_popup(None);
    } else if front_is_text_menu {
        let _ = state.resolve_popup(None);
    }
    state.perform_edit_action(EditAction::Paste)
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use rune_objc::{AnyObject, BOOL, ClassBuilder, NO, Sel, lookup_class, msg_send_super, objc_bool, sel};

    use super::{EditAction, from_selector_name};
    use crate::platform::ios::host::objc::add_method;
    use crate::platform::ios::view::{dispatch_edit_action, query_can_perform};

    /// Registers `canPerformAction:withSender:`, `copy:`, `cut:`, `paste:`, `selectAll:`, `undo:`,
    /// and `redo:` on `RuneView`.
    ///
    /// # Safety
    /// Must be called once while constructing `RuneView`'s `UIView` subclass.
    pub(in crate::platform::ios) unsafe fn register_methods(builder: &mut ClassBuilder) {
        // SAFETY: all method encodings and signatures match UIKit's `UIResponder` ABI contracts.
        unsafe {
            add_method!(
                builder,
                sel!(canPerformAction:withSender:),
                c"B@::@",
                can_perform_action => extern "C-unwind" fn(*mut AnyObject, Sel, Sel, *mut AnyObject) -> BOOL
            );
            add_method!(builder, sel!(copy:), c"v@:@", edit_copy => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(cut:), c"v@:@", edit_cut => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(paste:), c"v@:@", edit_paste => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(selectAll:), c"v@:@", edit_select_all => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(undo:), c"v@:@", edit_undo => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(redo:), c"v@:@", edit_redo => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
        }
    }

    extern "C-unwind" fn can_perform_action(
        this: *mut AnyObject,
        _cmd: Sel,
        action: Sel,
        sender: *mut AnyObject,
    ) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return NO;
            }
            if action == sel!(runeMenuCommand:) {
                // SAFETY: UIKit calls `canPerformAction:withSender:` on the main thread.
                return objc_bool(unsafe {
                    crate::native_menu::ios::can_perform_menu_command(sender)
                });
            }
            if let Some(edit_action) = action.name().to_str().ok().and_then(from_selector_name) {
                // SAFETY: UIKit calls `canPerformAction:withSender:` on the main thread with a live `RuneView`.
                let allowed = unsafe { query_can_perform(this, edit_action) };
                return objc_bool(allowed);
            }
            // SAFETY: forward unrecognized selectors to `UIView`'s superclass implementation.
            unsafe {
                if let Some(superclass) = lookup_class(c"UIView") {
                    msg_send_super![this, superclass, canPerformAction: action, withSender: sender]
                } else {
                    NO
                }
            }
        }))
        .unwrap_or(NO)
    }

    extern "C-unwind" fn edit_copy(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `copy:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Copy) };
    }

    extern "C-unwind" fn edit_cut(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `cut:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Cut) };
    }

    extern "C-unwind" fn edit_paste(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `paste:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Paste) };
    }

    extern "C-unwind" fn edit_select_all(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `selectAll:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::SelectAll) };
    }

    extern "C-unwind" fn edit_undo(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `undo:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Undo) };
    }

    extern "C-unwind" fn edit_redo(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `redo:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Redo) };
    }
}

#[cfg(target_os = "ios")]
pub(super) use uikit::register_methods;