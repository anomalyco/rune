//! Focused-target IME privacy hint queries (`El::private_input`).

use super::*;

impl RuntimeCore {
    /// Whether the active editable text field or [`El::ime_cursor`](crate::El::ime_cursor) asks
    /// the input method not to learn from typed text ([`El::private_input`](crate::El::private_input)).
    ///
    /// Always `true` when the focused IME target is secure (including inherited
    /// [`El::secure`](crate::El::secure) ancestry) or advertises
    /// [`ImePurpose::Password`](crate::ImePurpose::Password).
    #[inline]
    #[doc(hidden)] pub fn ime_private(&self) -> bool {
        self.focused_ime_is_secure()
            || self.edit.ime_private
            || self.edit.ime_purpose == crate::ImePurpose::Password
    }

    /// Whether the currently focused editable text field asks the input method not to learn from
    /// typed text ([`El::private_input`](crate::El::private_input)).
    ///
    /// Returns `false` when no editable field is focused (or when it is read-only, disabled,
    /// hidden, or exiting), and always returns `true` for secure fields (including inherited
    /// [`El::secure`](crate::El::secure) ancestry).
    #[cfg_attr(
        not(any(target_os = "android", any(test, feature = "test-helpers"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn focused_editable_private_input(&self) -> bool {
        if self.focused_editable_input().is_none() {
            return false;
        }
        self.focused_ime_is_secure()
            || self.focused_input().is_some_and(|i| i.private_input)
            || self.focused_index().is_some_and(|idx| self.tree.node(idx).private_input())
    }
}
