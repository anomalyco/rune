//! Element construction and edit-access bindings for [`SecretInput`](crate::SecretInput).

use super::*;

/// Builds an always-secure text field bound to a non-`Clone` [`SecretInput`](crate::SecretInput).
///
/// The field starts redacted and masked (`El::single_line` when `secret.is_single_line()` is
/// `true`, fixed multi-line mask otherwise) with no undo, copy, cut, or IME. Internally, the
/// built element holds a frame-scoped `TextEdit` clone inside `InputSpec` (matching
/// `text_input`), which `TextEdit::drop` volatile-zeroizes on drop. Pair with
/// [`El::on_secret_edit`] to bind app state and call
/// [`SecretInput::expose_secret`](crate::SecretInput::expose_secret) inside [`El::on_submit`]
/// instead of cloning plaintext into event payloads.
pub fn secret_input(secret: &crate::edit::SecretInput, style: TextStyle) -> El {
    crate::runtime::hooks::register_edit();
    let field = text_input(secret.as_secure_edit(), style);
    if secret.is_single_line() { field.single_line() } else { field }
}

impl El {
    /// Binds a [`secret_input`] field to a [`SecretInput`](crate::SecretInput) in app state.
    /// Wrap capturing closures in [`secret_edit_access`] if Rust needs help tying the borrow to
    /// `S`.
    #[inline]
    pub fn on_secret_edit<S: 'static>(
        self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut crate::edit::SecretInput + 'static,
    ) -> Self {
        crate::runtime::hooks::register_edit();
        if self.cold.get().and_then(|c| c.input.as_ref()).is_none() {
            return self;
        }
        self.on_secret_edit_handler(SecretEditLens::new(f))
    }

    /// Fallible form of [`El::on_secret_edit`] for a [`SecretInput`](crate::SecretInput) that may
    /// no longer exist when an event arrives (for example inside a closed modal dialog).
    #[inline]
    pub fn on_secret_edit_opt<S: 'static>(
        self,
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut crate::edit::SecretInput> + 'static,
    ) -> Self {
        crate::runtime::hooks::register_edit();
        if self.cold.get().and_then(|c| c.input.as_ref()).is_none() {
            return self;
        }
        self.on_secret_edit_handler(SecretEditLens::new_opt(f))
    }
}

/// Pins a closure to the signature [`El::on_secret_edit`] needs, so Rust ties the returned borrow
/// to the state.
pub fn secret_edit_access<S, F: for<'a> Fn(&'a mut S) -> &'a mut crate::edit::SecretInput>(
    f: F,
) -> F {
    crate::runtime::hooks::register_edit();
    f
}

/// Pins a fallible closure to the signature [`El::on_secret_edit_opt`] needs, so Rust ties the
/// returned borrow to the state.
pub fn secret_edit_access_opt<
    S,
    F: for<'a> Fn(&'a mut S) -> Option<&'a mut crate::edit::SecretInput>,
>(
    f: F,
) -> F {
    crate::runtime::hooks::register_edit();
    f
}