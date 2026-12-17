//! Keymap configuration builder on [`App`].

use crate::input::keymap::Keymap;

impl<S: 'static> crate::App<S> {
    /// Installs an opt-in declarative [`Keymap`] for this app's window(s).
    ///
    /// Bindings evaluate after active IME composition, [`App::on_key_capture`], outside
    /// [`El::key_layer`](crate::El::key_layer), and [`El::on_key_preview`](crate::El::on_key_preview),
    /// and before [`El::on_key`](crate::El::on_key), [`El::on_input_key`](crate::El::on_input_key),
    /// and default `TextEdit` editing. When omitted, existing key dispatch is unchanged.
    ///
    /// Use [`Tx::set_keymap`](crate::Tx::set_keymap) / [`Tx::clear_keymap`](crate::Tx::clear_keymap)
    /// to update bindings dynamically at runtime (for example after editing user preferences).
    pub fn keymap(mut self, keymap: Keymap) -> Self {
        self.runtime.keymap = Some(keymap);
        self
    }
}
