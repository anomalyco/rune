- **Android survives a panic in its native handlers, and the Wayland/X11 overlays refuse
  malformed compositor and server values.** Every JNI entry point in the host, document-pick,
  clipboard and text-selection bridges now runs its body inside `catch_unwind`: a panic (from
  the app, the runtime or its `RefCell`s) is logged to logcat and the handler returns, where
  before it reached `panic_cannot_unwind` and aborted the process. A Wayland layer-shell
  surface given a `wl_pointer.axis` of `NaN`/infinity/huge magnitude now scrolls by a bounded
  value instead of poisoning the wheel event, touch and pointer positions are bounded the same
  way, and a `wl_keyboard.key` that would overflow XKB's keycode offset is dropped instead of
  panicking or aliasing keycode 7. A `wl_keyboard.keymap` allocation is fallible (no abort on
  a huge advertised size), a primary-selection offer whose peer advertises endless distinct
  text MIME types stays at its 64-entry cap while keeping the best MIME an offer started with,
  the X11 CPU frame buffer's size is overflow-checked and capped at 256 MiB, an `Xft.dpi` of
  `NaN` or a non-positive number no longer scales an overlay's position and size by `NaN`, and
  a Wayland foreign-display watch thread is always joined before winit disconnects the
  `wl_display` it was reading (no use after free).
