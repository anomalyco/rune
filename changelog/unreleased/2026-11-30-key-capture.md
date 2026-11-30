- **`App::on_key_capture`: a window-wide keymap hears every key first.** It runs for each key
  going down before anything that has focus (a field, `El::on_key`, focus navigation, a modal's
  Escape), as a web page's capture-phase `keydown` on `window` does, and returns true to take the
  key; a key it leaves goes on unchanged. Keys mid-composition stay the input method's.
  `Tx::text_focused` says when a text field that takes typing has focus, so an app's keymap
  leaves that field its typing and editing keys, and Escape can close the field's panel instead
  of only blurring it.
