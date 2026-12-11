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

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
    use objc2::{msg_send, sel};

    use super::{EditAction, from_selector_name};
    use crate::platform::ios::view::{dispatch_edit_action, query_can_perform};

    /// Registers `canPerformAction:withSender:`, `copy:`, `cut:`, `paste:`, `selectAll:`, `undo:`,
    /// and `redo:` on `RuneView`.
    ///
    /// # Safety
    /// Must be called once while constructing `RuneView`'s `UIView` subclass.
    pub(in crate::platform::ios) unsafe fn register_methods(builder: &mut ClassBuilder) {
        // SAFETY: all method encodings and signatures match UIKit's `UIResponder` ABI contracts.
        unsafe {
            builder.add_method(
                sel!(canPerformAction:withSender:),
                can_perform_action
                    as extern "C" fn(*mut AnyObject, Sel, Sel, *mut AnyObject) -> Bool,
            );
            builder.add_method(
                sel!(copy:),
                edit_copy as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
            builder.add_method(
                sel!(cut:),
                edit_cut as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
            builder.add_method(
                sel!(paste:),
                edit_paste as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
            builder.add_method(
                sel!(selectAll:),
                edit_select_all as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
            builder.add_method(
                sel!(undo:),
                edit_undo as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
            builder.add_method(
                sel!(redo:),
                edit_redo as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
        }
    }

    extern "C" fn can_perform_action(
        this: *mut AnyObject,
        _cmd: Sel,
        action: Sel,
        sender: *mut AnyObject,
    ) -> Bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return Bool::NO;
            }
            if action == sel!(runeMenuCommand:) {
                // SAFETY: UIKit calls `canPerformAction:withSender:` on the main thread.
                return Bool::new(unsafe {
                    crate::native_menu::ios::can_perform_menu_command(sender)
                });
            }
            if let Some(edit_action) = action.name().to_str().ok().and_then(from_selector_name) {
                // SAFETY: UIKit calls `canPerformAction:withSender:` on the main thread with a live `RuneView`.
                let allowed = unsafe { query_can_perform(this, edit_action) };
                return Bool::new(allowed);
            }
            // SAFETY: forward unrecognized selectors to `UIView`'s superclass implementation.
            unsafe {
                if let Some(superclass) = AnyClass::get(c"UIView") {
                    msg_send![super(&*this, superclass), canPerformAction: action, withSender: sender]
                } else {
                    Bool::NO
                }
            }
        }))
        .unwrap_or(Bool::NO)
    }

    extern "C" fn edit_copy(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `copy:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Copy) };
    }

    extern "C" fn edit_cut(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `cut:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Cut) };
    }

    extern "C" fn edit_paste(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `paste:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Paste) };
    }

    extern "C" fn edit_select_all(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `selectAll:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::SelectAll) };
    }

    extern "C" fn edit_undo(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `undo:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Undo) };
    }

    extern "C" fn edit_redo(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        // SAFETY: UIKit delivers `redo:` on the main thread to a live `RuneView`.
        unsafe { dispatch_edit_action(this, EditAction::Redo) };
    }
}

#[cfg(target_os = "ios")]
pub(super) use uikit::register_methods;