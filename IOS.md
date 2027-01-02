# iOS

Rune runs natively on iOS with a UIKit shell (`crates/rune/src/platform/ios/`) that hosts a `CAMetalLayer`-backed `RuneView` over `rune::embed::LayerHost` and paces frames with `CADisplayLink`.

## Architecture

- **`RuneView` (`crates/rune/src/platform/ios/view.rs`)**:
  - Dynamically registered `UIView` subclass whose `+layerClass` returns `CAMetalLayer`.
  - Paced by a main-run-loop `CADisplayLink` (requesting 120 Hz on ProMotion via `CAFrameRateRange` on iOS 15+), converting `CADisplayLink.targetTimestamp` onto Rune's frame clock via `crates/rune/src/platform/ios/pacing.rs` and `LayerHost::frame_at`.
  - Forwards multi-touch `UITouch` streams (`touchesBegan` / `Moved` / `Ended` / `Cancelled`) into `Runtime::touch`.
  - Handles indirect trackpad continuous/discrete scroll (`UIPanGestureRecognizer` with `allowedScrollTypesMask`), pinch (`UIPinchGestureRecognizer`), and rotation (`UIRotationGestureRecognizer`) for iPhone Mirroring and iPadOS trackpads/mice (`crates/rune/src/platform/ios/trackpad.rs`, `view/trackpad.rs`), enabling synthesized trackpad momentum and elastic edge bounce by default (honoring `App::trackpad_momentum(false)`). Apps bundled with `scripts/ios-app` set `UIApplicationSupportsIndirectInputEvents = true` in `Info.plist`.
  - Forwards `safeAreaInsetsDidChange` (`UIEdgeInsets` `top, left, bottom, right` mapped to Rune's `[top, right, bottom, left]`) into `Cx::safe_area()`.
  - Exposes `Cx::display_features()` (empty slice by default on current iOS devices) and `rune::ios::set_display_features` / `Runtime::set_display_features` for tests or future foldable hardware APIs.
  - Follows `traitCollectionDidChange:` (`UIUserInterfaceStyle` and `preferredContentSizeCategory`) and `tintColorDidChange` (`UIView.tintColor`) into `Cx::system_dark()`, `Cx::system_text_scale()`, and `Cx::accent()`.
  - Observes `UIApplication` foreground/background/active/terminate/memory-warning notifications plus `UIAccessibilityReduceMotionStatusDidChangeNotification` and `UIContentSizeCategoryDidChangeNotification`, wiring `App::on_visibility`, `App::on_focus`, `App::on_rest`, `App::on_memory_warning`, `App::on_close`, and `App::on_quit`, trimming caches/atlases on background and memory warnings, and pausing `CADisplayLink` before Metal forbids drawables.
  - Hosts a transparent `scrollsToTop` sentinel `UIScrollView` so tapping the status bar glides the focused or primary vertical scrollable list back to the top (`Runtime::scroll_to_top`).
  - **Opt-in shake & screenshot hooks**: forwards `motionEnded:withEvent:` (`UIEventSubtypeMotionShake`) into `App::on_shake` only when no focused text field has undo or redo history (keeping shake-to-undo priority), and observes `UIApplicationUserDidTakeScreenshotNotification` for `App::on_screenshot` only while the callback is registered and the view is visible (removed on hide and teardown).
- **Text input & editing**:
  - `RuneTextInput` (`crates/rune/src/platform/ios/text/`) conforms to `UITextInput`, `UIKeyInput`, and `UITextInputTraits`, backed by a synchronous shadow document (`doc.rs`) supporting `insertText:`, `deleteBackward`, `setMarkedText:`, `unmarkText`, and `replaceRange:withText:` for autocorrect, predictive bar, dictation, floating cursor (`input/navigation.rs`), and shake / three-finger undo (`undo.rs`).
  - System Writing Tools (`El::writing_tools` / `WritingTools`, `crates/rune/src/platform/ios/text/writing_tools.rs`): publishes `writingToolsBehavior` and `allowedWritingToolsResultOptions` on `RuneTextInput` (auto-disabled for `.secure()`, `ImePurpose::{Password, Terminal}`, and non-prose `InputMode`), runtime-probes `UIWritingToolsCoordinator` on iOS 18.2+ (keeping the iOS 15.0 deployment target intact), and forwards UIKit's Writing Tools `suggestedActions` in `UIEditMenuInteractionDelegate`.
  - Adaptive image glyphs / Genmoji (`El::on_adaptive_glyph` / `AdaptiveGlyph`, `crates/rune/src/platform/ios/text/adaptive_glyph.rs`): publishes `supportsAdaptiveImageGlyph` (`YES` only for focused editable non-secure fields registering `on_adaptive_glyph`) and handles `insertAdaptiveImageGlyph:replacementRange:` via runtime-probed `NSAdaptiveImageGlyph` selectors on iOS 18.0+ (keeping the iOS 15.0 deployment target intact), enforcing a 16 MiB payload cap and UTF-16 boundary-checked replacement ranges so `rune-edit` stays binary-free (store the asset in app state, insert a `Mark::Pill`, and render inline via `El::pill_inline_image`).
  - Native selection handle overlays (`SelectionHandlesOverlay` in `crates/rune/src/platform/ios/field_touch.rs`) and `UIEditMenuInteraction` / `UIMenuController` (`edit_menu.rs`, coordinated in `view/selection.rs`).
- **Clipboard, drag and drop & haptics**:
  - `UIPasteboard` clipboard backend (`crates/rune-transfer/src/clipboard/ios.rs`) handling plain text, HTML, RTF, PNG, custom MIME offers, metadata-only iOS 16+ change-count/type checks, and local-only expiring secrets.
  - System drag and drop via `UIDragInteraction` and `UIDropInteraction` on `RuneView` (`crates/rune/src/platform/ios/drag_drop.rs` and `view/drag_drop.rs`), routing external file, photo/image, sanitized URL, and plain-text drops into `El::on_drop_files` / `El::on_drop_file_handles` / `El::on_drop_text` with bounded async `NSItemProvider` staging, and exporting `El::drag_out` (`DragItem`) payloads out of the app.
  - `UIFeedbackGenerator` haptics dispatch (`crates/rune/src/platform/ios/haptics.rs`, flushed in `view/step.rs`) mapping semantic `Haptic` variants onto `UIImpactFeedbackGenerator`, `UISelectionFeedbackGenerator`, and `UINotificationFeedbackGenerator`.
- Exposes Rune's owned `rune-a11y` accessibility tree to VoiceOver, Switch Control, and Voice Control via `UIAccessibilityElement`s (`crates/rune-runtime-a11y/src/a11y/ios.rs` + `crates/rune/src/platform/ios/accessibility.rs`) with 100 ms scroll-throttled updates, custom actions, adjustable increment/decrement, three-finger page scrolling, escape dismissal, and `UIAccessibilityPostNotification` announcements.
- **State machine (`crates/rune/src/platform/ios/machine.rs`)**:
  - Pure `rune::machine` state machine covering surface attachment, zero-size layout guards, rotation/resize, foreground/background trips, idle `CADisplayLink` pausing (0% CPU at rest), `Attempt`-checked timed wakes over `main_queue::on_main_after`, safe-area/keyboard insets, appearance changes, and touch cancellation.
  - Compiles and runs unit tests on every host target (Windows, Linux, macOS).
- **Entry points**:
  - **Standalone (`rune::run` / `App::run`)**: `crates/rune/src/platform/ios/host.rs` registers `RuneIosAppDelegate` and `RuneIosSceneDelegate` and launches `UIApplicationMain` with a full-screen `UIWindow` hosting `RuneView`. Call `rune::ios::app_delegate_class()` or `rune::ios::scene_delegate_class()` before `App::run` to force registration and attach extra selectors (for example via `class_addMethod`) without relying on internal class names; apps that need to inspect scene callbacks Rune already owns (such as non-web `NSUserActivity` payloads) can declare a custom `UISceneDelegateClassName` in `Info.plist` and forward `window`, `setWindow:`, and the `UISceneDelegate` / `UIWindowSceneDelegate` callbacks to a per-scene `[[cls alloc] init]` instance of `rune::ios::scene_delegate_class()`.
  - **Embedded UIKit / SwiftUI (`rune::ios::view` / `rune::ios::view_app`)**: returns an owned `UIView *` (`RuneView *`) plus C FFI helpers (`rune_ios_view_wake`, `rune_ios_view_pause`, `rune_ios_view_resume`, `rune_ios_view_set_keyboard_inset`, `rune_ios_view_destroy`, `rune_ios_open_url`), wrapped by the Swift package at `ios/RuneView/`.
- **Links, URL schemes, and document pickers**:
  - **Outgoing links**: `Tx::open_url` / `Tx::open_url_then` validate `http:`, `https:`, and `mailto:` URLs and open them via `UIApplication.sharedApplication.openURL:options:completionHandler:`.
  - **Incoming URL schemes & universal links**: `RuneIosAppDelegate` (`application:openURL:options:`, `application:continueUserActivity:restorationHandler:`), `RuneIosSceneDelegate` (`scene:willConnectToSession:options:`, `scene:openURLContexts:`, `scene:continueUserActivity:`), `[RuneView handleOpenURL:]`, `rune::ios::handle_open_url`, `rune_ios_open_url`, and `RuneViewHandle.openURL(_:)` all deliver into `App::on_open_url`.
  - **Document pickers**: `Tx::open_file`, `Tx::open_files`, `Tx::open_folder`, `Tx::save_file`, `Tx::pick_file`, `Tx::pick_files`, and `Tx::pick_save_file` present `UIDocumentPickerViewController` with `UTType` filter mapping and security-scoped URL access (`startAccessingSecurityScopedResource` / `stopAccessingSecurityScopedResource`).
  - **Apple Pay (opt-in `pay` feature)**: `Tx::pay` and `rune::pay::{available, available_for}` present `PKPaymentAuthorizationController` (`crates/rune/src/platform/ios/pay.rs`), returning only the opaque `PKPaymentToken.paymentData` UTF-8 payload in `PaymentResult::Paid`. `PassKit.framework` is linked only when `pay` is enabled.
  - **System calendar (opt-in `calendar` feature)**: `rune::calendar::{available, access, request_access, events}` reads expanded occurrences from `EKEventStore` off the UI thread (`crates/rune/src/platform/ios/calendar.rs`), using `requestFullAccessToEventsWithCompletion:` on iOS 17+ (with `requestAccessToEntityType:completion:` fallback on iOS 15–16) and normalizing all-day events to half-open local-midnight bounds. `EventKit.framework` is linked only when `calendar` is enabled; opting-in apps must declare `NSCalendarsFullAccessUsageDescription` (plus `NSCalendarsUsageDescription` for iOS 15–16) in `Info.plist`.
- **Shared Apple infrastructure**:
  - `rune-core::main_queue` provides `on_main_after` (`dispatch_after_f`) for timed main-queue wakes on Apple targets.
  - `rune-text` shares CoreFoundation name collation (`CFStringCompareWithOptionsAndLocale`), Apple system font fallback tables, CoreText UI font resolution (`System Font`, `.SF UI`, `.SF UI Mono`), non-PingFang CJK fallback via CoreText's cascade list, and Core Text colour emoji rasterization for iOS `emjc` `sbix` strikes.
  - `rune-gpu` exposes `with_layer` and `native` on both macOS and iOS.

## Prerequisites

- macOS with Xcode and the iOS SDK (`xcodebuild`, `codesign`, `xcrun simctl`).
- Rust iOS targets:
  ```sh
  rustup target add aarch64-apple-ios aarch64-apple-ios-sim
  # Optional Intel simulator target for --universal-sim:
  rustup target add x86_64-apple-ios-sim
  ```

## Bundling a standalone app (`scripts/ios-app`)

`scripts/ios-app` builds a Rune binary for iOS, assembles an `.app` bundle with `Info.plist` (including `CADisableMinimumFrameDurationOnPhone` for 120 Hz ProMotion and `UIApplicationSceneManifest` referencing `RuneIosSceneDelegate` for the UIKit scene lifecycle) and `PrivacyInfo.xcprivacy`, optionally compiles or scales an app icon (`--icon`), signs the bundle (`--sign`), and optionally packages a `.ipa` (`--ipa`).

Build and launch `examples/ios-hello` on the booted iOS Simulator:

```sh
scripts/ios-app examples/ios-hello --target sim --install
```

Build a release simulator bundle and `.ipa` with a PNG icon:

```sh
scripts/ios-app examples/ios-hello \
  --target sim \
  --release \
  --name RuneHello \
  --bundle-id dev.rune.hello \
  --icon path/to/AppIcon-1024.png \
  --ipa
```

Build and sign for a physical iOS device:

```sh
scripts/ios-app examples/ios-hello \
  --target device \
  --release \
  --bundle-id com.example.runehello \
  --sign "Apple Development: Your Name (TEAMID)" \
  --provisioning-profile path/to/dev.mobileprovision \
  --entitlements path/to/entitlements.plist \
  --ipa
```

Run `scripts/ios-app --help` for the full flag list (including `--binary`, `--info-plist`, `--privacy-manifest`, `--no-sign`, and `--deployment-target`).

## Building an XCFramework (`scripts/ios-lib`)

`scripts/ios-lib` compiles a `staticlib` Rune crate for iOS device and/or Simulator, stages public C headers plus a `module.modulemap`, and packages them with `xcodebuild -create-xcframework`.

Build both device (`aarch64-apple-ios`) and Apple Silicon Simulator (`aarch64-apple-ios-sim`) slices in release mode:

```sh
scripts/ios-lib examples/ios-hello
# Output: target/ios/RuneView.xcframework
```

Build directly into the local Swift package directory for Simulator development (add `--universal-sim` to include `x86_64-apple-ios-sim` via `lipo`):

```sh
scripts/ios-lib examples/ios-hello --target sim --debug --out ios/RuneView
# Output: ios/RuneView/RuneView.xcframework
```

Run `scripts/ios-lib --help` for all options (`--target all|sim|device|sim-x86_64`, `--headers`, `--name`, `--features`, `--deployment-target`).

## Embedding with the `ios/RuneView` Swift package

`ios/RuneView/Package.swift` provides a ready-to-use Swift package (`RuneView`, iOS 15+) wrapping `CRuneView` (`Sources/CRuneView/include/RuneView.h`) and the Apple frameworks required by Rune (`UIKit`, `QuartzCore`, `Metal`, `CoreText`, `CoreGraphics`, `CoreFoundation`).

When `ios/RuneView/RuneView.xcframework` is present (generated by `scripts/ios-lib --out ios/RuneView`), `Package.swift` automatically attaches it as a `binaryTarget` for iOS builds. If your Xcode project links its own Rust static library or XCFramework directly, `ios/RuneView` still compiles against `CRuneView` with no binary artifact required inside `ios/RuneView/`.

### 1. Export a C view factory from Rust

Compile your crate with `crate-type = ["staticlib", "rlib"]` and export a `#[unsafe(no_mangle)]` constructor returning `rune::ios::view` or `rune::ios::view_app`:

```rust,ignore
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn my_app_create_view() -> *mut std::ffi::c_void {
    rune::ios::view_app(app())
}
```

### 2. Add `ios/RuneView` to your Xcode project or `Package.swift`

Add the local package at `ios/RuneView` (in Xcode: **File -> Add Package Dependencies -> Add Local...**), then build the XCFramework into it:

```sh
scripts/ios-lib path/to/your-crate --out ios/RuneView
```

Declare your app's factory function in your bridging header (or include it in `--headers` when running `scripts/ios-lib`):

```c
void *my_app_create_view(void);
```

### 3. Embed in SwiftUI (`RuneHostView`)

`RuneHostView` hosts `RuneViewController` via `UIViewControllerRepresentable` (forwarding UIKit memory warnings and per-screen `SystemChrome` updates) and deduplicates `scenePhase` transitions via `Coordinator` and `RuneHostLifecycle` (pausing Metal rendering in `.background` and resuming when leaving `.background` while visible); the hosted `RuneView` observes UIKit keyboard frame notifications directly to animate `Cx::keyboard_inset()`:

```swift
import RuneView
import SwiftUI

struct ContentView: View {
    private let handle = RuneViewHandle()

    var body: some View {
        RuneHostView(factory: { my_app_create_view() }, handle: handle)
            .ignoresSafeArea()
    }
}
```

Call `handle.wake()` from any thread whenever Swift updates state shared with Rust.

### 4. Embed in UIKit (`RuneViewController`)

```swift
import RuneView
import UIKit

let controller = RuneViewController(factory: { my_app_create_view() })
```

`RuneViewController` coordinates `viewDidDisappear` pauses and `viewWillAppear` resumes through `RuneHostLifecycle` (avoiding duplicate transitions) and forwards memory warnings and per-screen `SystemChrome` updates; the hosted `RuneView` observes UIKit keyboard frame notifications directly to animate `Cx::keyboard_inset()`.

### Ownership notes

- `rune::ios::view` / `view_app` returns a `+1` retained `RuneView *` (`UIView *`).
- `RuneViewController` (used directly or hosted by `RuneHostView`) transfers that `+1` reference to ARC via `Unmanaged<UIView>.fromOpaque(raw).takeRetainedValue()`. When ARC deallocates the view, `RuneView`'s Objective-C `dealloc` automatically invalidates the `CADisplayLink` and tears down the `LayerHost`.
- Only call `rune_ios_view_destroy` from raw unmanaged C/Objective-C callers that did not hand ownership to ARC.

## Staying mobile-ready

- Pad full-screen roots with `Cx::safe_area()` and reserve `bottom.max(cx.keyboard_inset())` for soft keyboards.
- Keep touch targets at least 44 pt and provide touch paths for every keyboard shortcut.
- Gate desktop-only APIs (system tray, global shortcuts, native desktop file dialogs) behind `cfg`.

## Continuous integration

`.github/workflows/ios.yml` runs on `macos-15` for pull requests and `dev` pushes touching core crates (`rune`, `rune-core`, `rune-paint`, `rune-present`, `rune-gpu`, `rune-image`, `rune-text`, `rune-transfer`), `examples/ios-hello`, `ios/`, `scripts/ios-*`, or `Cargo.*` (plus `workflow_dispatch`):

- Checks `aarch64-apple-ios` across the core crates and `examples/ios-hello`.
- Runs `swift test` in `ios/RuneView`.
- Builds `RuneView.xcframework` for `aarch64-apple-ios-sim` via `scripts/ios-lib` and builds `ios/RuneView` for `generic/platform=iOS Simulator` with `xcodebuild`.
- Bundles `ios-hello.app` and `ios-hello.ipa` for `aarch64-apple-ios-sim` via `scripts/ios-app`.

## Follow-up slices

- Rendered magnifying loupe view during selection-handle drags (`FieldTouchState` tracks the focal point; `SelectionHandlesOverlay` currently renders start/end handles only).
- `UITextInteraction`.
- Split-process iPhone dev mode (Mac hot-patching driving an iOS `LayerHost` player over USB).
- Dedicated `target_os = "tvos"` (Apple TV, Rust Tier-3 target) backend; UIKit `UIPress.type` fallback mapping for directional arrows, Select, Menu, and PageUp/PageDown (when `UIPress.key` is `nil`) is already wired in `crates/rune/src/platform/ios/{keys.rs,presses.rs}`.
