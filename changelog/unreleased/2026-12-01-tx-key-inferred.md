- **`Tx::key_inferred`: tell inferred modifier releases from physical key-ups.** When
  `App::modifier_keys()` synthesizes a `Key::Modifier { pressed: false }` release from a
  modifier-state change (`PhysicalInput::Modifiers`) or focus loss (`PhysicalInput::FocusLost`)
  rather than a physical key-up, `Tx::key_inferred()` is true in `App::on_key`,
  `El::on_input_key`, and `El::on_key_up` (false for physical presses and releases, direct
  `Runtime::key`, non-modifier keys, and outside key handlers). Same-frame leading
  `Modifiers` changes (such as Windows `WM_KEYUP`/`WM_SYSKEYUP`) defer to a queued physical
  release of the same key so real key-ups stay non-inferred.
