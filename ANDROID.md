# Android

Rune runs natively on Android without `winit`'s event loop at runtime: a small Kotlin host (`dev.rune.RuneActivity` and `dev.rune.RuneView`) owns an Android `SurfaceView` and `Choreographer`, and drives Rune's `LayerHost` directly over an `ANativeWindow` via JNI.

## Architecture

- **Rust host (`crates/rune/src/platform/android/`)**:
  - `machine.rs`: pure lifecycle state machine covering surface creation, resize/rotation, `surfaceDestroyed`/`surfaceCreated` trips, configuration-change detach/reattach, `onPause`/`onResume`, Choreographer scheduling deduplication, insets, dark mode, and Back navigation.
  - `host/` (`mod.rs`, `jni.rs`, `emit.rs`, `selection.rs`): JNI bridge bound in `JNI_OnLoad` via `RegisterNatives`, connecting `dev.rune.RuneView` to `AndroidSurface` and the in-activity `PageStack` when `App::try_run` runs.
  - `stack.rs`, `page.rs` (`page/`): in-activity full-screen page stack supporting `open_window`, `App::window`, `WindowHandle` routing, Escape-first Back navigation, `on_close_request`, and `on_close`.
  - `input.rs`, `ime_window.rs`, `editor.rs`: `InputConnection` key/IME translation, UTF-16 paragraph-window cache, and `EditorInfo` (`inputType` / `imeOptions`) mapping.
  - `selection.rs`, `selection_jni.rs`: pure state machine and JNI bridge for native selection handles, floating `ActionMode` toolbar, `Magnifier`, and 4-second caret-handle timeout.
  - `a11y.rs` (with `crates/rune/src/a11y/android/`): TalkBack `AccessibilityNodeProvider` and touch-exploration hover via Rune's owned `rune-a11y` Android JNI bridge (`jni-sys`).
  - `haptics.rs`: haptic feedback dispatch via `View.performHapticFeedback` and `HapticFeedbackConstants`.
  - `links.rs`: incoming `Intent.ACTION_VIEW` URL validation and strict UTF-16 JNI decoding into `App::on_open_url`.
  - `logcat.rs`: forwards Rust panics (`E/Rune`) and any `stdout`/`stderr` descriptor pointing at `/dev/null` (`I/Rune`) to Android logcat, leaving live host streams untouched (and supporting `rune::android_main!(start, redirect_stdio = false)` to opt out unconditionally).
- **Embedded surface (`rune::embed::LayerHost`)**:
  - Accepts an `ANativeWindow *` via `LayerHost::from_native_window`.
  - Supports `LayerHost::detach_surface` and `LayerHost::attach_native_window` so the `Runtime<S>`, app state, and GPU device survive across Home/return surface destruction.
  - Uses `wgpu::Limits::downlevel_defaults()` automatically on adapters with 16 KiB uniform buffer limits (Android GLES) while supporting Vulkan and GLES.
- **Kotlin host (`crates/rune/android/src/main/java/dev/rune/`)**:
  - `RuneActivity`: full-screen edge-to-edge `Activity` requesting `Window.FEATURE_NO_TITLE` and `SOFT_INPUT_ADJUST_NOTHING`, reading the shared library name from manifest meta-data `dev.rune.lib_name`, retaining the live Rust runtime across configuration-change recreations (`onRetainNonConfigurationInstance` / `isChangingConfigurations`) while releasing all destroyed `Activity`/`RuneView` references cleanly, forwarding `Intent.ACTION_VIEW` deep links from `onCreate` (when `savedInstanceState == null`) and `onNewIntent` (skipping `FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`) into `App::on_open_url`, moving task-root activities to the back on unhandled Back so state survives launcher re-entry, and launching Storage Access Framework document pickers for `RuneView`.
  - `RuneView`: `SurfaceView` + `Choreographer.FrameCallback` forwarding surface lifecycle, configuration-change detach/reattach (`detachForConfigChange` and the `retainedHostToken` constructor parameter), display density, system bars/display cutout, soft keyboard inset, dark mode, Back presses, TalkBack `AccessibilityNodeProvider` / hover delegation, haptic feedback, outgoing `Intent.ACTION_VIEW` link launches (`openUrl`), incoming deep-link dispatch (`handleViewIntent`, `handleOpenUrl`), and Storage Access Framework document picks (`onDocumentPick`, `onDocumentPickActivityResult`, `deliverDocumentPick`, `openDocument`).
  - `RuneInputConnection`: direct `InputConnection` implementation bridging Android soft keyboards (composing spans, `replaceText`, surrounding text queries) to `RuneView`.
  - `RuneSelectionOverlay`: native theme selection-handle `PopupWindow`s (48dp touch targets), floating `ActionMode` toolbar, and `Magnifier` (API 28+).
  - `RuneClipboard` / `RuneClipboardProvider`: wraps Android's `ClipboardManager` for plain text, HTML, sensitive secrets (`ClipDescription.EXTRA_IS_SENSITIVE`), change revisions (`OnPrimaryClipChangedListener`), image paste via `ContentResolver`, and image copy via an unexported `ContentProvider`.
  - `RunePhotoPicker` / `RunePhotoPickerState`: drives `Tx::pick_photos` via `MediaStore.ACTION_PICK_IMAGES` (API 33+ and API 30–32 with R extension 2+, requesting ordered selection on API 35+ / R extension 9+) with `Intent.ACTION_OPEN_DOCUMENT` fallback, surviving configuration changes across `RuneActivity`/`RuneView` recreation.
  - `RuneShare` / `RuneShareProvider`: drives `Tx::share` through `Intent.createChooser` (reporting `EXTRA_CHOSEN_COMPONENT` via a one-shot `PendingIntent` broadcast receiver and `Ok(None)` on dismissal or unreported outcomes after a 120 ms settle window), surviving configuration changes across `RuneActivity`/`RuneView` recreation and serving shared files read-only via opaque 128-bit tokens.
  - `RuneCredentials`: backs `rune::credentials::Credentials::system()` with a non-exportable `AndroidKeyStore` AES-256-GCM key (fresh random 96-bit IV per write, canonical `(service, account)` GCM AAD) and `MODE_PRIVATE` `SharedPreferences` (`dev.rune.credentials.v1`). Apps enabling Android Auto Backup should exclude `dev.rune.credentials.v1.xml` because Keystore keys do not transfer across devices; unrecoverable or tampered blobs surface cleanly as `CredentialError::Failed`.
  - `RuneAppWidget`: process-wide AndroidX-free bridge for `rune::android::{request_widget_update, notify_widget_view_data_changed}`, broadcasting explicit `AppWidgetManager.ACTION_APPWIDGET_UPDATE` intents and notifying collection views from any Rust thread.
  - `RuneNotifications` / `RuneNotificationPayload`: AndroidX-free helper (`RuneNotifications.tapIntent(context, activity, id, info)`) that builds an explicit, immutable `PendingIntent` routing notification taps from an app-owned Kotlin/Java service (such as `FirebaseMessagingService`) into `rune_notify::on_click` without loading the Rust `.so` or creating a `RuneView`.
  - `RuneDeviceSignals`: opt-in, AndroidX-free listener helper for `App::on_shake` (`SensorManager` `TYPE_ACCELEROMETER` at `SENSOR_DELAY_UI`, registered only while subscribed and resumed, unregistered on pause/stop/teardown) and `App::on_screenshot` (Android 14+ / API 34+ `Activity.registerScreenCaptureCallback`, registered only while subscribed, started, and `android.permission.DETECT_SCREEN_CAPTURE` is granted; no-op on older API levels or when the permission is omitted).
  - `RuneMediaPlayer` / `RuneHlsEngine`: AndroidX-free hardware video and audio playback via `MediaExtractor` + `MediaCodec` + `ImageReader` + `AudioTrack` for progressive files/streams, with automatic routing to Android's framework `MediaPlayer` (`NuPlayer`) + `ImageReader` on an owned `HandlerThread` for HLS playlists (`.m3u8` fast path plus bounded HTTP manifest sniffing on `MediaExtractor` `IOException`, supporting live streams, ABR resolution changes, metadata probing, and still-frame decoding without Gradle or Media3/AndroidX AARs).
- **Document picker (`Tx::pick_file`, `Tx::pick_files`, `Tx::pick_save_file`)**:
  - Handle-based dialogs launch `ACTION_OPEN_DOCUMENT` (single or multi-select with filter extensions mapped to MIME types) or `ACTION_CREATE_DOCUMENT` (with the suggested file name).
  - Picked `content://` URIs are wrapped in `FileHandle::from_provider` backed by `ContentResolver.openFileDescriptor(..)` (`RuneView.openDocument`), duplicating the descriptor into `std::fs::File` with `FD_CLOEXEC` and keeping the `ParcelFileDescriptor` alive until the stream drops so `ParcelFileDescriptor.close()` notifies the provider (MediaStore rescan / cloud upload) only after all bytes are written and closed, without copying into app cache.
  - Path-based dialogs (`open_file`, `open_files`, `save_file`, `open_folder`) are refused with a `FileDialogError`. Embedding hosts with their own `Activity` set `RuneView.onDocumentPick` and hand the result back via `onDocumentPickActivityResult` or `deliverDocumentPick`.
- **Photo picker (`Tx::pick_photos`)**:
  - Uses `MediaStore.ACTION_PICK_IMAGES` on API 33+ and Android 11–12 with R extension version 2+ (requesting ordered multi-select on API 35+ / R extension 9+), falling back to `Intent.ACTION_OPEN_DOCUMENT` on older devices or when the system picker cannot be launched.
  - `RuneActivity` reserves rotating `startActivityForResult` codes `REQUEST_CODE_PHOTO_PICK` (`0x5260..=0x5267`, 8 slots) and retains pending picks across configuration changes. Picked `content://` URIs arrive as read-only `FileHandle`s in selection order with metadata from `ContentResolver`. Embedding hosts can set `RuneView.onPhotoPick` (falling back to `onDocumentPick` when unset) and forward results via `onPhotoPickActivityResult` or `deliverPhotoPickResult`.
- **User-presence / biometric prompt (`Tx::request_user_presence`)**:
  - AndroidX-free host helper (`RuneUserPresence`) wired automatically by `RuneActivity`:
    - **API 30+**: `BiometricPrompt` with `setAllowedAuthenticators(BIOMETRIC_STRONG | DEVICE_CREDENTIAL)` when `allow_device_credential` is `true` (omitting `setNegativeButton`, which Android rejects alongside device credentials), or `BIOMETRIC_STRONG` plus `setNegativeButton` otherwise.
    - **API 29**: `BiometricPrompt` with `setDeviceCredentialAllowed(true)` (omitting `setNegativeButton`) when allowed, or biometric plus `setNegativeButton` otherwise.
    - **API 28**: `BiometricPrompt` (with `setNegativeButton`) for biometric-only requests, and `KeyguardManager.createConfirmDeviceCredentialIntent` via `onActivityResult` when `allow_device_credential` is `true`.
    - **API 26–27**: `KeyguardManager.createConfirmDeviceCredentialIntent` when `allow_device_credential` is `true`; biometric-only requests return `UserPresenceError::Unavailable` instead of silently downgrading.
  - Active `BiometricPrompt` requests cancel on `onPause()` and `onDestroy()` (pending API 26–28 `KeyguardManager` activity results survive the pause caused by launching the system credential screen and cancel on `onDestroy()`). Results are request-id fenced on both sides.
  - Embedding hosts with their own `Activity` set `RuneView.onUserPresence` and deliver answers via `deliverUserPresenceSuccess`, `deliverUserPresenceCancelled`, `deliverUserPresenceUnavailable`, `deliverUserPresenceNotEnrolled`, `deliverUserPresenceLockedOut`, `deliverUserPresenceFailed`, or `onUserPresenceActivityResult`.
- **Google Pay payment sheet (`Tx::pay`, opt-in `pay` feature)**:
  - AndroidX-free, AAR-free reflection helper (`RunePayment`) wired automatically by `RuneActivity` (`REQUEST_CODE_PAYMENT = 0x5268`, retaining launched sheets across configuration changes). Resolves `com.google.android.gms:play-services-wallet` only when the host app bundles it, runs `PaymentsClient.isReadyToPay` then `loadPaymentData` via `AutoResolveHelper`, and returns only `paymentMethodData.tokenizationData.token` in `PaymentResult::Paid`.
  - Embedding hosts with their own `Activity` can override `RuneView.onPayment` and reply via `deliverPaymentPaid`, `deliverPaymentCancelled`, or `deliverPaymentFailed`.
- **System calendar (`rune::calendar`, opt-in `calendar` feature)**:
  - AndroidX-free helper (`RuneCalendar`) bound lazily only when `calendar` is enabled, querying `CalendarContract.Instances` and `CalendarContract.Calendars` off the UI thread with `READ_CALENDAR` permission checks and `SecurityException` handling, normalizing UTC-midnight all-day events to half-open local-midnight bounds, and forwarding `REQUEST_CODE_READ_CALENDAR = 0x5269` via `RuneActivity` / `RuneView.handleRequestPermissionsResult`. Opting-in apps must declare `android.permission.READ_CALENDAR` in `AndroidManifest.xml`.
- **Insets and Back**:
  - Hardware system bars and display cutouts map to `Cx::safe_area()` (`[top, right, bottom, left]` in dp).
  - Soft keyboard overlap maps separately to `Cx::keyboard_inset()` (dp from bottom) so `El::on_edge_drag` bands stay bound to hardware chrome while views can pad by `cx.safe_area()[2].max(cx.keyboard_inset())` and focused text fields auto-scroll above the keyboard.
  - Foldable display features (`WindowLayoutInfo` / `FoldingFeature`) map to `Cx::display_features()` in logical dp via an AndroidX-free reflection helper (`RuneDisplayFeatures`, started/stopped by `RuneActivity` in `onStart`/`onStop`, supporting Vendor API 1 and 2+). Declare `<uses-library android:name="androidx.window.extensions" android:required="false" />` inside `<application>` in `AndroidManifest.xml` so foldable devices expose window extensions while non-foldables stay unaffected (empty list). Embedded hosts can also call `RuneView.onDisplayFeaturesChanged(packed, density)`. On desktop, preview layouts without hardware via `RUNE_DISPLAY_FEATURES="fold,vertical,half-opened,400,0,0,800"` or `Runtime::set_display_features`.
  - System Back always routes `Key::Escape` through a synchronous zero-dt frame and asks the runtime whether the key was consumed (`take_key_consumed`). Consumed (closing a modal/panel, blurring a focused text field, cancelling a drag, or an app `on_key` returning `true`) keeps the Activity open and schedules a redraw; unconsumed (including when a non-text control such as a button keeps focus) delegates to Android to leave the Activity.

## Prerequisites

- Rust targets:
  ```sh
  rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
  ```
- Android SDK (`ANDROID_HOME`) with a platform (`platforms/android-*`) and build-tools (`aapt2`, `d8`, `zipalign`, `apksigner`).
- Android NDK (`ANDROID_NDK_LATEST_HOME` or `$ANDROID_HOME/ndk/*`).
- `kotlinc` and `keytool` (JDK) on `PATH`.

## Building and running `examples/android-hello`

Build a signed debug APK without Gradle:

```sh
bash scripts/android-run.sh --build-only --abi x86_64
```

Install and launch on a running emulator or connected device:

```sh
bash scripts/android-run.sh --abi x86_64       # x86_64 emulator
bash scripts/android-run.sh --abi arm64-v8a    # arm64 device or emulator
bash scripts/android-run.sh --abi armeabi-v7a  # 32-bit ARM device (Android TV / Fire TV / Android Go)
adb logcat -s Rune
```

### 32-bit ARM devices (`armeabi-v7a`)

Rune supports 32-bit ARM Android targets (`armv7-linux-androideabi`, NDK clang wrapper prefix `armv7a-linux-androideabi`) for Android TV, Google TV, Fire TV sticks, and Android Go devices alongside 64-bit `arm64-v8a`:

```sh
# Single-ABI helper script
bash scripts/android-run.sh --abi armeabi-v7a

# Universal release APK covering both 64-bit and 32-bit ARM devices
rune android build --release --abi arm64-v8a,armeabi-v7a
```

- **Optional `avif` feature on 32-bit ARM**: native `rav1d` decoding is omitted on `target_arch = "arm"` so builds with `--features rune/avif` succeed cleanly on `armv7-linux-androideabi`. AVIF container probing (`probe_raster` / `probe_raster_with_format`) stays active, while decoding AVIF bytes resolves gracefully to `Image::error`.

### Debug symbols, APK size, and opt-in compact packaging (download size vs. installed size)

By default—for both debug and `--release` builds—`rune android build`/`run` and `scripts/android-run.sh`:

- **Strip `.debug_*` (DWARF) sections from a staged copy of `lib/<abi>/*.so`** via the NDK's `llvm-strip --strip-debug` before packaging, while leaving the unstripped `target/<triple>/<profile>/lib<stem>.so` untouched on the host for `lldb`, `ndk-stack`, and `llvm-symbolizer` (keeping `.symtab` and `.eh_frame` intact; if `llvm-strip` is absent or fails, packaging warns and falls back to the unstripped `.so`). Pass `--keep-debug-symbols` (or `keep_debug_symbols = true`, independent of `--compact`) to package the unstripped `.so` directly.
- **Store `lib/<abi>/*.so` uncompressed and 16 KiB-aligned** (`zipalign -P 16 4`) and run `d8`, letting Android `mmap` native code directly from the APK without extracting a second copy onto device storage during installation (keeping installed storage smaller and preserving Android 15+ 16 KiB page-size direct-mapping compatibility).

| Mode | APK packaging | `target/` `.so` (host symbolication) | Tradeoff |
| --- | --- | --- | --- |
| Default | Staged `llvm-strip --strip-debug`, uncompressed 16 KiB-aligned `.so`, `d8` | Untouched (full symbols) | Small APK and small installed footprint; direct `mmap` from APK; full host symbolication |
| `--compact` | Staged `llvm-strip --strip-all` (`--strip symbols`), level-9 deflated `.so` + R8 DEX, `extractNativeLibs="true"` | Untouched (full symbols) | Smallest APK download; Android extracts `.so` to app storage at install time (pass `--strip debuginfo` to keep `.symtab` for on-device tombstones) |
| `--minify --strip symbols` | Staged `llvm-strip --strip-all`, uncompressed 16 KiB-aligned `.so` + R8 DEX, `extractNativeLibs="false"` | Untouched (full symbols) | Smallest installed footprint; avoids storing a second extracted `.so` copy on device |
| `--keep-debug-symbols` | Unstripped `.so` in APK (can add ~800+ MiB of DWARF on untrimmed dev builds) | Untouched (full symbols) | Keeps DWARF inside the APK; silences the oversized `.so` build note |

#### Cutting `target/` disk usage and link time on dev builds

Standalone apps created outside this repository inherit Cargo's default `[profile.dev]` (`debug = 2` for every dependency), which can produce an ~800+ MiB unstripped `.so` in `target/` before staging strips it. When an unstripped `.so` exceeds 250 MiB (and `--keep-debug-symbols` is not set), `rune android` prints a note recommending the same dev profile split used by this repository's root `Cargo.toml`:

```toml
[profile.dev]
debug = "line-tables-only"

[profile.dev.package."*"]
debug = false
```

That drops DWARF from dependencies (`rune`, `wgpu`, `harfrust`, …) to shrink `target/` and speed up linking while keeping app-crate `file:line` tables for host symbolication (and `core::panic::Location` panic file/line strings, `.symtab` function names, `debug_assert!`, and logcat remain intact).

#### Opt-in compact packaging flags

When minimizing APK download size matters more than direct-from-APK mapping, opt in with composable flags (or the `--compact` shorthand):

- `--compress-native-libs` (`compress_native_libs = true`): deflates `lib/<abi>/*.so` and `classes*.dex` at maximum compression (level 9) and stages a copy of `AndroidManifest.xml` with `android:extractNativeLibs="true"` on `<application>` if omitted. If `AndroidManifest.xml` explicitly sets `android:extractNativeLibs="false"`, packaging stops with an error rather than overriding your manifest decision. Compressed libraries reduce `.apk` download size substantially, but Android extracts them into app storage at install time (increasing installed disk footprint and install time instead of `mmap`ing directly from the APK).
- `--minify` (`minify = true`) + repeatable `--proguard-rules <file>` (`proguard_rules = [...]`): shrinks and optimizes `classes*.dex` with R8 (`com.android.tools.r8.R8` from `build-tools/lib/d8.jar`, warning and falling back to `d8` if R8 or `java` is unavailable), combining `aapt2 link --proguard` manifest rules, Rune's shipped `crates/rune/android/proguard-rules.pro` (keeping `dev.rune.**` for JNI/callbacks and suppressing compile-only `org.jetbrains.annotations.**` warnings), and any consumer rules. Shrinking DEX does not change native-library extraction or `mmap` behavior.
- `--strip <none|debuginfo|symbols>` (`strip = "..."`): choose staged `.so` stripping (`debuginfo` runs `llvm-strip --strip-debug`; `symbols` runs `llvm-strip --strip-all` to also drop `.symtab`/`.strtab` while preserving `.dynsym` and keeping `target/` unstripped for host symbolication).
- `--compact` (`compact = true`): shorthand enabling `--compress-native-libs`, `--minify`, and defaulting `strip` to `symbols` when neither `--strip` nor `--keep-debug-symbols` is set.
- `--keep-debug-symbols` (`keep_debug_symbols = true`): shorthand for `--strip none`; skip staged stripping and package the unstripped `.so`.

To shrink the compiled `.so` itself on release builds, opt out of unused `rune` features with `default-features = false` (for example enabling `direct-vulkan` while omitting `wgsl-compiler`, `cpu-boot`, `desktop-shell`, and `devtools` when not needed), and consider `panic = "abort"` with `-C force-unwind-tables=no` in your release profile to drop `.eh_frame` / `.gcc_except_table` unwind tables (the panic hook still logs to logcat before aborting; internal `catch_unwind` boundaries become process aborts).

```sh
# Cross-platform CLI (`rune android build`)
rune android build --release --abi arm64-v8a --compact
rune android build --release --abi arm64-v8a,armeabi-v7a
rune android build --release --abi arm64-v8a --minify --proguard-rules android/proguard-rules.pro
rune android build --abi arm64-v8a --keep-debug-symbols

# Repo helper script (`scripts/android-run.sh`)
bash scripts/android-run.sh --build-only --release --abi arm64-v8a --compact
```

Equivalent project defaults can be configured in `Cargo.toml` under `[package.metadata.rune.android]` or in `rune.toml` under `[android]`:

```toml
[android]
compact = true
# Or enable each tradeoff independently:
# compress_native_libs = true
# minify = true
# keep_debug_symbols = true
proguard_rules = ["android/proguard-rules.pro"]
# Optional Gradle-style extra shared libraries (`<dir>/<abi>/*.so`):
# jni_libs = ["android/jniLibs"]
# Optional local .jar / .aar Android libraries (pre-downloaded; no Maven resolution):
# libraries = ["libs/okhttp.jar", "libs/some-kit.aar"]
```

Pass repeatable `--jni-libs <dir>` (or `jni_libs = [...]` in `[android]` / `[package.metadata.rune.android]`) to package extra native `.so` libraries laid out like Gradle's `jniLibs` (`<dir>/<abi>/*.so`). They are resolved during `.so` `DT_NEEDED` verification alongside the NDK sysroot, staged with the same `--strip` mode (without mutating the originals), and packed into `lib/<abi>/` with the same compression and 16 KiB alignment as the main library.

Pass repeatable `--library <file>` (or `libraries = [...]` in `[android]` / `[package.metadata.rune.android]`) to include local `.jar` and `.aar` libraries in `rune android build` and `rune android run` (opt-in; builds without `libraries` are unchanged):

- **Bytecode**: standalone `.jar` files plus each `.aar`'s `classes.jar` and `libs/*.jar` are appended to the `kotlinc` and `javac` classpaths and passed as program inputs to `d8` or R8.
- **Resources and assets**: each `.aar`'s `res/` is compiled with `aapt2 compile` and linked via `aapt2 link -R` overlays (earlier libraries override later ones, and the app's own `res/` overrides all libraries), with `R.java` emitted for each library's `package` via `--extra-packages`. Non-empty `assets/` directories are passed with `-A`.
- **Manifest**: each `.aar`'s `AndroidManifest.xml` is checked against the app's `minSdkVersion` and merged into a staged `AndroidManifest.xml` (top-level permissions, features, `queries`, and `supports-screens`, plus `<application>` activities, services, receivers, providers, `meta-data`, `uses-library`, `uses-native-library`, `property`, and `profileable`). App entries win on duplicate `(tag, android:name)`, shorthand component names (`.Foo`) resolve against the library's `package`, `${applicationId}` expands to the app's package ID, and `tools:*` attributes are stripped (`tools:node="remove"` / `"removeAll"` elements are skipped).
- **Native libraries and R8 rules**: each `.aar`'s `jni/<abi>/*.so` is validated, `DT_NEEDED`-checked, stripped, and packed just like `jni_libs`, and `proguard.txt` is passed to R8 when `--minify` is enabled (before app `proguard_rules`).
- **Scope**: Rune reads plain local files only and does not resolve Maven/Gradle transitive dependencies (download the full set of `.jar`/`.aar` files with Gradle or Coursier first, omitting duplicate `kotlin-stdlib` JARs). Full AGP manifest-merger directives (such as `tools:replace` or deep attribute-level merging), custom manifest placeholders other than `${applicationId}`, and ZIP64 `.aar` archives are not supported.

## Writing an Android Rune app

Compile your crate as a `cdylib` and export the entry point with `rune::android_main!`:

```rust,ignore
use rune::{App, AppSpec, Cx, El, col, text};

fn view(_: &(), cx: &mut Cx<()>) -> El {
    let [top, right, bottom, left] = cx.safe_area();
    let bottom = bottom.max(cx.keyboard_inset());
    col().w_full().h_full().pt(top).pr(right).pb(bottom).pl(left).child(text("Hello"))
}

pub fn start() {
    App::new(AppSpec::new("Hello", (360.0, 800.0), || (), view)).run();
}

rune::android_main!(start);
```

Include `crates/rune/android/src/main/java` in your Android project and declare `dev.rune.RuneActivity` with `android:theme="@android:style/Theme.DeviceDefault.NoActionBar"` (avoiding a title bar on the starting window; `RuneActivity` also requests `Window.FEATURE_NO_TITLE`), `android:hardwareAccelerated="false"` on the `<activity>` element (not on `<application>`), `<meta-data android:name="dev.rune.lib_name" android:value="your_crate" />`, and `android:windowSoftInputMode="adjustNothing"`.

`RuneView` renders into its own GPU-backed `SurfaceView` `ANativeWindow`, so `RuneActivity`'s `ViewRootImpl` does not need `ThreadedRenderer` (`hwui`). Disabling View hardware acceleration on `<activity>` (leaving `<application>` hardware-accelerated) avoids triple-buffering `ViewRootImpl`'s full-screen `BLASTBufferQueue` during IME insets animations; Android allows enabling hardware acceleration per `Window` at runtime, not disabling it. If your activity embeds hardware-only Android views (`WebView`, `TextureView`, or map views) in the same activity window, omit `android:hardwareAccelerated="false"`, or keep it on the activity and set `WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED` on a `Dialog`'s `window` before calling `show()`.

`RuneActivity` automatically retains the live Rust runtime across Activity configuration-change recreations (rotation, locale, `fontScale`, dark mode, or multi-window resize) without re-running `AppSpec.init`, preserving open pages, scroll offsets, focus, and text input while releasing the destroyed `Activity` and `RuneView`, and syncs Android 13+ per-app `LocaleManager.getApplicationLocales()` merged ahead of `Configuration.locales` into `rune::system_languages()`, `rune_i18n::system_languages()`, and `Cx::locale()`. Adding `android:configChanges="orientation|screenSize|screenLayout|smallestScreenSize|uiMode|keyboard|keyboardHidden|navigation|density|fontScale|locale|layoutDirection"` to your `<activity>` declaration is still recommended as an optimization to avoid Activity recreation overhead on common changes.

### Incoming links (`App::on_open_url` and `intent-filter`)

Register `App::on_open_url` in Rust and add an `ACTION_VIEW` `<intent-filter>` to `dev.rune.RuneActivity` in `AndroidManifest.xml` (with `android:exported="true"` and `android:launchMode="singleTask"` or `"singleTop"` so links delivered while the app is running route to `onNewIntent` instead of spawning a duplicate activity):

```xml
<activity
    android:name="dev.rune.RuneActivity"
    android:exported="true"
    android:hardwareAccelerated="false"
    android:launchMode="singleTask"
    android:windowSoftInputMode="adjustNothing">
    <meta-data
        android:name="dev.rune.lib_name"
        android:value="your_crate" />
    <intent-filter>
        <action android:name="android.intent.action.MAIN" />
        <category android:name="android.intent.category.LAUNCHER" />
    </intent-filter>
    <intent-filter>
        <action android:name="android.intent.action.VIEW" />
        <category android:name="android.intent.category.DEFAULT" />
        <category android:name="android.intent.category.BROWSABLE" />
        <data android:scheme="myapp" />
    </intent-filter>
</activity>
```

- **Cold launch & rotation**: `RuneActivity.onCreate` forwards the launch intent only when `savedInstanceState == null` and delivers it before the first frame, so rotating or recreating the activity does not replay the link.
- **Recents**: intents carrying `Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY` are ignored so reopening the app from Recents does not replay a stale deep link.
- **Warm launch**: `RuneActivity.onNewIntent` calls `setIntent(intent)`, delivers the URI immediately (including repeated opens of the same URL), and wakes the next frame.
- **App Links**: for verified `https://` links, add `android:autoVerify="true"` on `<intent-filter>` with `<data android:scheme="https" android:host="example.com" />`.
- **Embedded hosts**: activities that host `RuneView` directly can call `runeView.handleViewIntent(intent)` (in `onCreate` when `savedInstanceState == null` and in `onNewIntent`) or `runeView.handleOpenUrl(url)`.
- **Testing**: `adb shell am start -a android.intent.action.VIEW -d "myapp://callback?code=1"`.

### Incoming shared content (`App::on_share` and `intent-filter`)

Register `App::on_share` in Rust and add `ACTION_SEND` and/or `ACTION_SEND_MULTIPLE` `<intent-filter>` blocks to `dev.rune.RuneActivity` in `AndroidManifest.xml` (with `android:exported="true"` and `android:launchMode="singleTask"` or `"singleTop"` so shares delivered while the app is running route to `onNewIntent`):

```xml
<intent-filter>
    <action android:name="android.intent.action.SEND" />
    <category android:name="android.intent.category.DEFAULT" />
    <data android:mimeType="text/plain" />
</intent-filter>
<intent-filter>
    <action android:name="android.intent.action.SEND" />
    <action android:name="android.intent.action.SEND_MULTIPLE" />
    <category android:name="android.intent.category.DEFAULT" />
    <data android:mimeType="image/*" />
</intent-filter>
```

- **Payload**: `App::on_share` receives a `SharedContent` with `text` (`EXTRA_TEXT`), `subject` (`EXTRA_SUBJECT`), `html` (`EXTRA_HTML_TEXT`), `mime` (`Intent.type`), and `files: Vec<FileHandle>` (`EXTRA_STREAM` and `ClipData` `content://` URIs, deduplicated in order).
- **Files**: each shared stream arrives as a read-only `FileHandle` backed by `ContentResolver.openFileDescriptor(uri, "r")` (with `.name()`, `.mime()`, and `.size()` populated from `ContentResolver` / `OpenableColumns`, and `.writer()` returning `io::ErrorKind::Unsupported`). Read files asynchronously (`FileHandle::read` / `read_range`) or on a worker thread rather than blocking the UI thread.
- **Cold launch, rotation, Recents, and warm launch**: follows the exact same rules as `App::on_open_url` (`savedInstanceState == null` in `onCreate`, skipping `FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`, delivering live shares via `onNewIntent`).
- **Embedded hosts**: activities hosting `RuneView` directly can call `runeView.handleShareIntent(intent)` in `onCreate` (when `savedInstanceState == null`) and in `onNewIntent`.
- **Testing**: `adb shell am start -a android.intent.action.SEND -t text/plain --es android.intent.extra.TEXT hi <pkg>/dev.rune.RuneActivity`.

### Notifications from an app-owned push service (`RuneNotifications`)

When a Kotlin or Java service (such as `FirebaseMessagingService`) posts a notification before the Rust library is loaded, build its content `PendingIntent` with `dev.rune.RuneNotifications.tapIntent` so taps reach `rune_notify::on_click` with the same `id` and `info` on both cold and warm starts:

```kotlin
val contentIntent = RuneNotifications.tapIntent(
    context = this,
    activity = RuneActivity::class.java,
    id = messageId,
    info = mapOf("session" to sessionId),
)
```

`tapIntent` loads no native library, targets `activity` explicitly inside `context`'s own package with `FLAG_UPDATE_CURRENT | FLAG_IMMUTABLE` (API 23+) and `FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_SINGLE_TOP | FLAG_ACTIVITY_CLEAR_TOP`, sets `Intent.setIdentifier(id)` on API 29+, and attaches a unique UUID deduplication nonce. It throws `IllegalArgumentException` if `info` exceeds 256 entries, the encoded payload exceeds 64 KiB of UTF-8, or any string contains an unpaired UTF-16 surrogate.

### Home screen widgets (`AppWidgetProvider`)

Android home screen widgets render inside the launcher process as `RemoteViews` rather than an in-process GPU `SurfaceView`, and launcher broadcasts can wake your process while no `Activity` or Rune `Runtime` is running. Keep widget rendering in a small, app-owned Kotlin `AppWidgetProvider` bundled with your app via `[android]` `sources = ["android/src"]` and `res = "android/res"` in `rune.toml` (or `[package.metadata.rune.android]` in `Cargo.toml`) so widget updates never load your Rust `.so` on a cold broadcast, and trigger refreshes from Rust through `rune::android::request_widget_update` (and `rune::android::notify_widget_view_data_changed` for collection widgets).

1. **Write an atomic snapshot off the UI thread and trigger a refresh from Rust**: write JSON (or another compact snapshot) to a temporary file inside `rune::android::files_dir()` inside `rune::task::spawn`, atomically replace the live snapshot with `std::fs::rename`, and call `rune::android::request_widget_update`:

```rust,ignore
#[cfg(target_os = "android")]
fn publish_inbox_widget(unread: u32, headline: String) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TMP: AtomicU64 = AtomicU64::new(1);

    let _ = rune::task::spawn("widget-snapshot", move || {
        let Some(dir) = rune::android::files_dir() else { return };
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("widget_snapshot.{}.{}.tmp", std::process::id(), seq));
        let dst = dir.join("widget_snapshot.json");
        let payload = serde_json::json!({ "unread": unread, "headline": headline }).to_string();
        if std::fs::write(&tmp, payload).is_ok() && std::fs::rename(&tmp, &dst).is_ok() {
            let _ = rune::android::request_widget_update(".InboxWidgetProvider");
            // For ListView / GridView / StackView widgets, pass the generated R.id.* value:
            // let _ = rune::android::notify_widget_view_data_changed(".InboxWidgetProvider", list_view_id);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    });
}
```

2. **Read the snapshot in Kotlin without `System.loadLibrary` and deep-link taps into `RuneActivity`**: place your provider under `android/src/.../InboxWidgetProvider.kt` and your layout/provider XML under `android/res/layout/widget_inbox.xml` and `android/res/xml/inbox_widget_info.xml`:

```kotlin
package com.example.myapp

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.widget.RemoteViews
import dev.rune.RuneActivity
import java.io.File
import org.json.JSONObject

class InboxWidgetProvider : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, appWidgetIds: IntArray) {
        val snapshot = File(context.filesDir, "widget_snapshot.json")
        val json = runCatching { JSONObject(snapshot.readText()) }.getOrNull()
        val unread = json?.optInt("unread", 0) ?: 0
        val headline = json?.optString("headline", "No new messages") ?: "No new messages"

        val openIntent = Intent(Intent.ACTION_VIEW, Uri.parse("myapp://inbox/42"), context, RuneActivity::class.java)
        val pending = PendingIntent.getActivity(
            context,
            0,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        for (id in appWidgetIds) {
            val views = RemoteViews(context.packageName, R.layout.widget_inbox)
            views.setTextViewText(R.id.widget_unread, unread.toString())
            views.setTextViewText(R.id.widget_headline, headline)
            views.setOnClickPendingIntent(R.id.widget_root, pending)
            manager.updateAppWidget(id, views)
        }
    }
}
```

3. **Register the `<receiver>` in `AndroidManifest.xml` and handle the tap in `App::on_open_url`**: declare the provider inside `<application>` and add the matching `<intent-filter>` (such as `<data android:scheme="myapp" />`) on `dev.rune.RuneActivity` as shown in [Incoming links](#incoming-links-appon_open_url-and-intent-filter):

```xml
<receiver
    android:name=".InboxWidgetProvider"
    android:exported="false">
    <intent-filter>
        <action android:name="android.appwidget.action.APPWIDGET_UPDATE" />
    </intent-filter>
    <meta-data
        android:name="android.appwidget.provider"
        android:resource="@xml/inbox_widget_info" />
</receiver>
```

- **Thread safety & no-op behavior**: `request_widget_update` and `notify_widget_view_data_changed` use a process-wide cached `RuneAppWidget` bridge initialized on the UI thread inside `RuneView`, so background `rune::task::spawn` calls never run `FindClass` on a worker thread. Both return `false` cleanly if no widget instances are pinned, the provider class name is invalid, or `RuneView` has not initialized yet.
- **No AndroidX required**: the pattern uses only framework `android.appwidget.*` APIs and works directly with `rune android build` (`sources = ["android/src"]`, `res = "android/res"`).

### Clipboard image copy (`RuneClipboardProvider`)

Plain text, HTML, sensitive secret copy, and image paste work out of the box. To also allow `Tx::copy_image` and rich image copies on Android, declare `dev.rune.RuneClipboardProvider` inside `<application>` in your `AndroidManifest.xml` (unexported, with temporary URI grants enabled so only the pasting app can read the image):

```xml
<provider
    android:name="dev.rune.RuneClipboardProvider"
    android:authorities="${applicationId}.rune.clipboard"
    android:exported="false"
    android:grantUriPermissions="true" />
```

When packaging directly with `aapt2` without Gradle, substitute your manifest `package` name for `${applicationId}` (for example `dev.rune.hello.rune.clipboard`). Apps that omit the `<provider>` entry receive `CopyImageError::Failed` on image copy without crashing or modifying the existing clipboard.

### Outgoing file sharing (`RuneShareProvider`)

Sharing text and URLs via `Tx::share` works out of the box. Selecting a target reports `Ok(Some(component))` (the target `ComponentName`'s flattened short string); dismissing the sheet, picking an in-sheet action such as Copy, or sharing from an embedded `RuneView` without `onShare` wired reports `Ok(None)`.

To also share local files on Android, declare `dev.rune.RuneShareProvider` inside `<application>` in your `AndroidManifest.xml` (unexported, with temporary read URI grants enabled):

```xml
<provider
    android:name="dev.rune.RuneShareProvider"
    android:authorities="${applicationId}.rune.share"
    android:exported="false"
    android:grantUriPermissions="true" />
```

When packaging directly with `aapt2` without Gradle, substitute your manifest `package` name for `${applicationId}` (for example `dev.rune.hello.rune.share`). `RuneShareProvider` exposes files read-only (`mode == "r"`) behind opaque 128-bit random tokens in a bounded 512-entry FIFO table, keeping entries past `onActivityResult` so receiving apps can finish reading streams. Apps that omit the `<provider>` entry receive `ShareError::Failed` when sharing files without crashing.

### Biometric authentication (`USE_BIOMETRIC`)

Apps that call `Tx::request_user_presence` should declare the normal `USE_BIOMETRIC` permission in `AndroidManifest.xml` (required by `BiometricPrompt` on API 28+):

```xml
<uses-permission android:name="android.permission.USE_BIOMETRIC" />
```

Without this permission, `BiometricPrompt` throws a `SecurityException` which Rune reports as `UserPresenceError::Failed`. On desktop, iOS, and web, `Tx::request_user_presence` returns `UserPresenceError::Unavailable` in v1.

### Network reachability (`ACCESS_NETWORK_STATE`)

Apps that read `Cx::network_status()` or subscribe to `App::on_network_change` should declare the normal `ACCESS_NETWORK_STATE` permission in `AndroidManifest.xml`:

```xml
<uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
```

Without this permission, `ConnectivityManager` queries fail with `SecurityException` and `RuneView` leaves `Cx::network_status()` at `NetworkStatus::UNKNOWN`.

### Performance & high refresh (120 Hz)

- **Display pacing, present offload & refresh vote**: `RuneView` paces frames strictly on demand through `Choreographer.FrameCallback` and forwards `frameTimeNanos` lag to anchor Rune's `FrameClock` to the vsync edge. On Vulkan surfaces with plain frames, `AndroidSurface` hands `encoder.finish()`, `queue.submit()`, and `queue.present()` off to a dedicated `PresentWorker` thread (elevated best-effort toward `THREAD_PRIORITY_URGENT_DISPLAY` / `THREAD_PRIORITY_DISPLAY` without downgrading higher inherited priority, draining before the next acquire, resize, reconfigure, or surface detach) so the Android UI thread returns to Choreographer and touch dispatch immediately instead of stalling behind `vkQueuePresentKHR`. On Android 11+ (API 30+), `RuneView` votes the active display's highest supported refresh rate at the current physical resolution via `Surface.setFrameRate` (`FRAME_RATE_COMPATIBILITY_DEFAULT`, plus `CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS` on API 31+) when above 60 Hz, and clears the vote on `onPause` / `surfaceDestroyed` so LTPO panels step down cleanly when backgrounded or idle. `AndroidSurface` configures `PresentMode::Mailbox` when advertised by the Vulkan swapchain (falling back to `AutoVsync`, never `Immediate`). On Android 13+ (API 33+), the host also opens an ADPF `APerformanceHintSession` dynamically via `libandroid.so` covering both the UI thread and `PresentWorker` (updating its thread list via `setThreads` on API 34+, reporting combined per-frame CPU/present durations against the active refresh budget, and emitting `notifyWorkloadReset(cpu=true, gpu=true)` on API 36+ when a gesture or frame wakes after `>= 500 ms` idle) while hardware Vulkan splits tile and overlay-chip spans onto outline-free `PinnedRect` / `PinnedGlyphAtlas` / `PinnedImageFast` pipelines.
- **Image grids**: Decoded premultiplied `ImageCache` images and alpha-tinted masks sample through a single hardware bilinear `textureSampleLevel` tap clamped to each atlas slot's own texel centres (`[lo + 0.5, hi + 0.5]`)—requiring no atlas gutter and running at single-tap cost even on fractional device-pixel rects and scaled thumbnails—and `srgb_encode` runs once per filtered pixel (skipped for tinted masks) instead of once per tap on `Rgba8Unorm` swapchains. Exact 1:1 device-pixel-aligned instances (including straight-alpha `Pixels`) also continue to promote to single-tap `IMAGE_FLAG_NEAREST` on GPU upload. For large photos in scrolling grids, decode thumbnails near the rendered pixel width via `ImageCache::file_scaled`.
- **Overdraw & rounded corners**: Avoid opaque root or card background fills behind full-bleed opaque images during full-screen scrolls, and put `El::radius` directly on the image element instead of wrapping each tile in `clip_rounded`.

### Capture exclusion (`FLAG_SECURE`)

Pass `App::exclude_from_capture(true)` or `WindowSpec::exclude_from_capture(true)`, or toggle at runtime with `WindowHandle::set_exclude_from_capture(bool)`, to hide app content from screenshots, screen recordings, casting, and the Recents thumbnail:

- Applied inside `RuneView` before the first frame (and re-applied on `onAttachedToWindow`) via both `Window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)` / `Window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)` on the hosting `Activity` window and `SurfaceView.setSecure(bool)` on `RuneView`.
- Toggling at runtime updates the live `Activity` window and refreshes the `SurfaceView` compositor layer without recreating the `Activity` or dropping Rust app state.
- For stacked in-activity pages (`open_window` / `App::window`), `FLAG_SECURE` stays active while any visible page requests capture exclusion and clears once none do.

### Translucent surfaces

Pass `WindowOptions::default().transparent(true)` via `App::window_options` or `WindowSpec::options` (and leave the root element without an opaque fill) to composite per-pixel alpha over what sits behind the `RuneView`:

- `RuneView` automatically switches its `SurfaceHolder` format to `PixelFormat.TRANSLUCENT` (`setSurfaceTranslucent(true)`).
- Rune clears the surface to transparent black (`[0, 0, 0, 0]`) and configures a translucent swapchain composite alpha mode (`PreMultiplied`, `PostMultiplied` with straight-alpha conversion, or `Inherit` on Vulkan; premultiplied EGL buffer compositing on GLES).
- The hosting Android `Window` must also allow translucency for content behind it to show through: for an overlay window (such as `TYPE_ACCESSIBILITY_OVERLAY`) set `WindowManager.LayoutParams.format = PixelFormat.TRANSLUCENT` and a transparent window background; for an `Activity`, use a translucent theme (`android:windowIsTranslucent="true"`, `android:windowBackground="@android:color/transparent"`). When compositing `RuneView` over sibling Android `View`s inside the same window, call `setZOrderOnTop(true)` (or `setZOrderMediaOverlay(true)` over another `SurfaceView`) on `RuneView`.
- `View.alpha` multiplies the whole surface layer uniformly and does not enable per-pixel surface transparency; leave `View.alpha` at `1.0` and use `WindowOptions::transparent` instead.

### Android TV (D-pad / remote navigation & Leanback)

Rune forwards hardware D-pad and TV remote keys from `RuneView` into its focus system so the same binary can run on phones, tablets, Android TV, and Fire TV:

- **Key mapping**:
  - `KEYCODE_DPAD_UP` / `DOWN` / `LEFT` / `RIGHT` -> `Key::Up` / `Down` / `Left` / `Right`.
  - `KEYCODE_DPAD_CENTER` (Select/OK), `KEYCODE_ENTER`, `KEYCODE_NUMPAD_ENTER` -> `Key::Enter`.
  - System **Back** -> `Key::Escape` (unconsumed Back exits/moves task to back via `RuneActivity`).
  - `KEYCODE_MENU` -> `Key::ContextMenu`.
  - `KEYCODE_MEDIA_*` (Play/Pause, Play, Pause, Stop, Next, Previous, Rewind, Fast-Forward) -> `Key::Media(...)` when opted in via `App::media_keys(true)`.
- **2D spatial focus & cold launch**:
  - Add `.directional_focus()` on your root or grid/shelf container (`El::directional_focus`) and mark cards/buttons `.focusable(true)`.
  - Unhandled arrow keys move focus geometrically to the nearest reachable descendant (weighted by primary-axis distance and orthogonal alignment), auto-scroll off-screen vertical and horizontal (`scroll_x`) targets into view, skip disabled/hidden/inert elements, and stay contained inside active modals. Focused `TextEdit` inputs, sliders, and `El::focus_group` controls keep their own arrow handling.
  - On cold launch (when nothing has focus), pressing any unmodified D-pad arrow enters the reachable `directional_focus` scope automatically — focusing an `El::autofocus()` descendant if present, else the first focusable descendant on `Down`/`Right` or the last on `Up`/`Left`. `RuneActivity` calls `runeView.requestFocus()` on startup so D-pad events arrive without a prior tap.
  - Enable `cx.press_on_return()` (or per-control `El::press_on_return()`) so `KEYCODE_DPAD_CENTER` / `Key::Enter` invokes `on_press` on the focused control.
- **Visible focus styling (distinct from hover)**:
  - Use `Cx::focus_ring`, `El::focus_ring` / `focus_ring_radius`, `El::focus_fill`, and `El::focus_border` for keyboard/remote-only (`:focus-visible`) styling, or `El::on_focus_change` + `Tx::focus_visible()` for custom card elevation/scale animations.
  - On Android TV (`UI_MODE_TYPE_TELEVISION`) and non-touch devices (`TOUCHSCREEN_NOTOUCH` without `FEATURE_TOUCHSCREEN`), `RuneView` automatically reports `Cx::touch_controls() == false` so responsive views can adapt target sizes and chrome (while still flipping to `true` dynamically if a touch event ever arrives).
- **Leanback manifest & banner**:
  - Supply a 320x180 px `xhdpi` landscape banner (`res/drawable-xhdpi/tv_banner.png`), mark touchscreen optional, declare `android.software.leanback` (`required="false"` for a shared phone + TV APK, or `"true"` for TV-only), and add `LEANBACK_LAUNCHER` to `dev.rune.RuneActivity`:

```xml
<uses-feature android:name="android.hardware.touchscreen" android:required="false" />
<uses-feature android:name="android.software.leanback" android:required="false" />

<application
    android:banner="@drawable/tv_banner"
    android:theme="@android:style/Theme.DeviceDefault.NoActionBar">
    <activity
        android:name="dev.rune.RuneActivity"
        android:exported="true"
        android:hardwareAccelerated="false"
        android:windowSoftInputMode="adjustNothing">
        <meta-data android:name="dev.rune.lib_name" android:value="your_crate" />
        <intent-filter>
            <action android:name="android.intent.action.MAIN" />
            <category android:name="android.intent.category.LAUNCHER" />
            <category android:name="android.intent.category.LEANBACK_LAUNCHER" />
        </intent-filter>
    </activity>
</application>
```

### Live inspection and automation (`--inspect-socket` over `adb forward` / `iproxy`)

Rune exposes the desktop `--inspect-socket` (`rune-inspect` v2 JSON-RPC) command vocabulary (`hello`, `windows`, `tree`, `tree.diff`, `find`, `action`, `input`, `snap`, `capture.save`, `wait`, `clock`, `window.appearance`) on Android and iOS so the same test scripts drive desktop and real devices without OS input-injection permissions.

#### Security and opt-in rules

- **Never enabled by default:** Neither Android nor iOS opens a listener unless explicitly opted in.
- **Debug / tooling builds only:** Binding is refused in release builds unless compiled with `--features rune/tooling` (or `rune/hot`). On Android, `RuneActivity` and `RuneView` additionally require `ApplicationInfo.FLAG_DEBUGGABLE` before forwarding the Intent extra.
- **Strict loopback only:** Listeners bind exclusively to `localabstract:<name>` (Android abstract Unix socket), `127.0.0.1:<port>`, or `[::1]:<port>`. Wildcard (`0.0.0.0`, `::`), LAN/WAN IPs, and hostnames are rejected.
- **Bounded framing and deterministic teardown:** Uses the same 1 MiB per-line request cap, client/in-flight budgets, and deterministic listener shutdown on detach/destroy as desktop.

#### Android workflow (`adb forward`)

1. Enable opt-in inspection in one of three ways (precedence order: `App::inspect_socket` > Intent extra > `RUNE_INSPECT_SOCKET`):
   - **Intent extra (no code change, debuggable APK only):**
     ```bash
     adb shell am start -n your.package/dev.rune.RuneActivity \
       --es dev.rune.INSPECT_SOCKET localabstract:rune-inspect
     ```
     (Or pass `127.0.0.1:9222` if you prefer loopback TCP.)
   - **Rust builder API:**
     ```rust
     App::new(spec)
         .inspect_socket("localabstract:rune-inspect")
         .run();
     ```
2. Forward a local host TCP port over USB with `adb forward`:
   ```bash
   # Abstract Unix socket (recommended on Android — no network permission needed)
   adb forward tcp:9222 localabstract:rune-inspect

   # Or loopback TCP if you bound 127.0.0.1:9222 on device
   adb forward tcp:9222 tcp:9222
   ```
3. Drive the running phone with the standard `rune inspect` CLI (or any newline-delimited JSON-RPC 2.0 client):
   ```bash
   rune inspect --socket tcp://127.0.0.1:9222 hello
   rune inspect --socket tcp://127.0.0.1:9222 tree
   rune inspect --socket tcp://127.0.0.1:9222 input --file scenario.json
   rune inspect --socket tcp://127.0.0.1:9222 wait --text "Done" --idle
   rune inspect --socket tcp://127.0.0.1:9222 snap /data/user/0/your.package/cache/screen.png
   ```
4. Remove the port forward when finished:
   ```bash
   adb forward --remove tcp:9222
   ```

#### iOS workflow (`iproxy` / Simulator)

iOS shares the same `rune-inspect` v2 protocol and `App::inspect_socket("127.0.0.1:9222")` (or `RUNE_INSPECT_SOCKET=127.0.0.1:9222` launch environment variable in debug/tooling builds):

- **iOS Simulator (shares macOS host loopback):**
  ```bash
  SIMCTL_CHILD_RUNE_INSPECT_SOCKET=127.0.0.1:9222 xcrun simctl launch booted your.bundle.id
  rune inspect --socket tcp://127.0.0.1:9222 tree
  ```
- **Physical iOS device over USB (`iproxy` from `libusbmuxd`):**
  ```bash
  # Launch with RUNE_INSPECT_SOCKET=127.0.0.1:9222 (or App::inspect_socket("127.0.0.1:9222"))
  iproxy 9222 9222
  rune inspect --socket tcp://127.0.0.1:9222 hello
  rune inspect --socket tcp://127.0.0.1:9222 input --file scenario.json
  ```