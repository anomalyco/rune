- **macOS bare executables keep their Dock icon on launch.** Non-bundled executables (such as plain
  `cargo build` binaries outside `<name>.app/Contents/MacOS/`) now use the plain main-thread
  launch path instead of running pre-`NSApplication.shared` background warm-up threads and
  task-role raises, avoiding a macOS 27 race that permanently left the Dock tile on the generic
  executable icon while keeping full parallel launch for `.app` bundles. `set_app_icon` and
  `set_app_icon_choice` also wait for `NSApplicationDidFinishLaunchingNotification` before
  applying a pre-`run` icon so `setApplicationIconImage` never races
  `-[NSApplication finishLaunching]`.
