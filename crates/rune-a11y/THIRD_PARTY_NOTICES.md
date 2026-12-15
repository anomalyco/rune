# Third-Party Notices (`rune-a11y`)

`crates/rune-a11y` has zero runtime or build dependency on external `accesskit*` crates.
Portions of `crates/rune-a11y` (including the macOS `NSAccessibility` bridge in `src/macos/`,
the Windows UI Automation bridge in `src/windows/`, the Linux AT-SPI2 D-Bus bridge in `src/linux/`,
the Android `AccessibilityNodeProvider` bridge in `src/android/`, the 2D geometry primitives in
`src/geometry.rs`, and the accessibility tree/text semantics) derive from or adapt the following
open-source projects:

- **AccessKit** (`accesskit`, `accesskit_consumer`, `accesskit_macos`, `accesskit_windows`, `accesskit_atspi_common`, `accesskit_unix`, `accesskit_android`) —
  Copyright 2022–2026 The AccessKit Authors.
  Licensed under the Apache License, Version 2.0 or the MIT License, at your option.
  <https://github.com/AccessKit/accesskit>

- **Chromium** (accessibility role/attribute abstractions derived via AccessKit) —
  Copyright 2018 The Chromium Authors.
  Licensed under the BSD-style license.
  <https://chromium.googlesource.com/chromium/src>

- **kurbo** (2D geometry primitives `Point`, `Vec2`, `Size`, `Rect`, `Affine`) —
  Copyright 2018 The kurbo Authors.
  Licensed under the Apache License, Version 2.0 or the MIT License, at your option.
  <https://github.com/linebender/kurbo>

- **objc2** (Objective-C method type-encoding helper in `src/macos/patch.rs`) —
  Copyright Mads Marquart and objc2 contributors.
  Licensed under the MIT License.
  <https://github.com/madsmtm/objc2>