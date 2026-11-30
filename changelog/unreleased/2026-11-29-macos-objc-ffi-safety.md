- **macOS callbacks no longer free what's running or unwind into AppKit.** Dropping a `Tray` from
  its own `TrayEvent::Activate` or `TrayEvent::Menu` callback no longer frees the click's target
  while the click is still running. Replacing the jump list's Dock menu clears the old menu's
  item targets first, and the Dock menu is handed to AppKit autoreleased, so neither can be freed
  while the Dock reads it. A file-promise drop lands once: callbacks after it are ignored, it
  waits until every receiver has been asked, and it counts old-style promises' file names. Its
  receivers are released on the main thread. A panic in the drop callbacks, a drag-out end
  callback, the quit-request hook, the media-key monitor or a main-queue job is caught and logged
  instead of aborting the app. A material view's `CATransaction` is committed even when the
  present panics.
