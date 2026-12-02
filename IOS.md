# iOS

Rune runs natively on iOS with a UIKit shell (`crates/rune/src/platform/ios/`) that hosts a `CAMetalLayer`-backed `RuneView` over `rune::embed::LayerHost` and paces frames with `CADisplayLink`.

## Architecture (M6 first slice)

- **`RuneView` (`crates/rune/src/platform/ios/view.rs`)**:
  - Dynamically registered `UIView` subclass whose `+layerClass` returns `CAMetalLayer`.
  - Paced by a main-run-loop `CADisplayLink` (requesting 120 Hz on ProMotion via `CAFrameRateRange` on iOS 15+).
  - Forwards multi-touch `UITouch` streams (`touchesBegan` / `Moved` / `Ended` / `Cancelled`) into `Runtime::touch`.
  - Forwards `safeAreaInsetsDidChange` (`UIEdgeInsets` `top, left, bottom, right` mapped to Rune's `[top, right, bottom, left]`) into `Cx::safe_area()`.
  - Follows `traitCollectionDidChange:` (`UIUserInterfaceStyle`) into `Cx::system_dark()`.
  - Observes `UIApplicationDidEnterBackgroundNotification`, `UIApplicationWillEnterForegroundNotification`, and `UIApplicationDidBecomeActiveNotification` so Metal never acquires drawables in the background.
- **State machine (`crates/rune/src/platform/ios/machine.rs`)**:
  - Pure `rune::machine` state machine covering surface attachment, zero-size layout guards, rotation/resize, foreground/background trips, idle `CADisplayLink` pausing (0% CPU at rest), `Attempt`-checked timed wakes over `main_queue::on_main_after`, safe-area/keyboard insets, appearance changes, and touch cancellation.
  - Compiles and runs unit tests on every host target (Windows, Linux, macOS).
- **Entry points**:
  - **Standalone (`rune::run` / `App::run`)**: `crates/rune/src/platform/ios/host.rs` registers `RuneIosAppDelegate` and launches `UIApplicationMain` with a full-screen `UIWindow` hosting `RuneView`.
  - **Embedded UIKit / SwiftUI (`rune::ios::view` / `rune::ios::view_app`)**: returns an owned `UIView *` (`RuneView *`) plus C FFI helpers (`rune_ios_view_wake`, `rune_ios_view_pause`, `rune_ios_view_resume`, `rune_ios_view_set_keyboard_inset`, `rune_ios_view_destroy`). See `examples/ios-hello/`.
- **Shared Apple infrastructure**:
  - `rune-core::main_queue` adds `on_main_after` (`dispatch_after_f`) for timed main-queue wakes on Apple targets.
  - `rune-text` shares CoreFoundation name collation (`CFStringCompareWithOptionsAndLocale`) and Apple system font fallback tables across macOS and iOS.
  - `rune-gpu` exposes `with_layer` and `native` on both macOS and iOS.

## Staying mobile-ready

- Pad full-screen roots with `Cx::safe_area()` and reserve `bottom.max(cx.keyboard_inset())` for soft keyboards.
- Keep touch targets at least 44 pt and provide touch paths for every keyboard shortcut.
- Gate desktop-only APIs (system tray, global shortcuts, native desktop file dialogs) behind `cfg`.

## Follow-up slices

- `UITextInput` / soft keyboard integration on Rune's `Ime` seam.
- VoiceOver accessibility bridge from Rune's AccessKit tree (#110).
- `UIPasteboard` clipboard integration and `UIFeedbackGenerator` haptics dispatch.
- Display-link target timestamp pacing in `LayerHost::frame`.
