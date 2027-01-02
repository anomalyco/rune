# rune-notify

System notifications for Rune apps: `UNUserNotificationCenter` on macOS and iOS, toast notifications on
Windows, `org.freedesktop.Notifications` or the XDG Notification portal
(`org.freedesktop.portal.Notification`) on Linux, and the browser `Notification` API on web
(`wasm32-unknown-unknown`). Elsewhere `available()` is false and every call
does nothing. Notifications are silent by default; call `Notification::sound(true)` to opt into
the system's default notification sound.

On Linux the first `available()`, `post` or `remove` connects to the session bus and waits up to
about 2.5 s for a notification backend, so make it after the first frame (`on_ready`). Inside a
Flatpak sandbox (`FLATPAK_ID` or `/.flatpak-info`), `rune-notify` uses
`org.freedesktop.portal.Notification` (gating v2 keys such as `sound` on `version >= 2`) and
falls back to `org.freedesktop.Notifications` if the portal is unavailable; outside a sandbox it
talks directly to `org.freedesktop.Notifications`. Buttons post where supported; text boxes
(`Notification::reply`) are left out.

| Call | What it does |
| --- | --- |
| `register(&Identity::new(id, name).icon(path))` | Windows: gives the process its `AppUserModelID` (which also groups its windows on the taskbar) and registers the name and icon its toasts show, under `HKEY_CURRENT_USER\Software\Classes\AppUserModelId\<id>`. Call it first thing in `main`, before a window opens. macOS reads both from the bundle. Linux writes nothing: notifications carry the name as their app name and the id as their desktop entry (`<id>.desktop`, where the server finds the app's icon). |
| `adopt(&Identity)` | Windows: the same identity in the process, written nowhere, for an app whose installer registered the `AppUserModelId\<id>` key and the activation scheme: toasts post under that id and open that scheme. A second call with the same id only changes the scheme, so an app can add it once it knows its install. |
| `available()` | Whether the app can post: a bundled `.app` on macOS and iOS, a registered one on Windows; on Linux, a notification server answers on the session bus. |
| `permission(cb)`, `request_permission(cb)`, `request_permission_with_options(options, cb)` | Reads the current system `Permission` (`Allowed`, `Provisional`, `NotDetermined`, `Denied`, or `Unavailable`) or asks the user on macOS, iOS, Android, and web without posting a notification. `request_permission` requests silent delivery (alert and badge on Apple); pass `PermissionOptions::new().sound(true)` to `request_permission_with_options` to also request sound authorization (`UNAuthorizationOptionSound`) on macOS and iOS. `cb` may run synchronously or on a background thread. |
| `interruptions_allowed()` | Returns `Option<bool>` for whether the OS currently allows normal notification interruptions (Do Not Disturb / Focus is off), without prompting: `SHQueryUserNotificationState` on Windows, cached `org.freedesktop.Notifications` `Inhibited` via D-Bus on Linux, lazy runtime-checked `INFocusStatusCenter` when authorized on macOS and iOS, `NotificationManager.getCurrentInterruptionFilter()` on Android API 23+, and `None` on web, headless mode, or when unavailable. |
| `open_settings()`, `open_settings_supported()` | Opens the system notification settings page for the app (macOS 13+ System Settings › Notifications › `<app>` via `NSWorkspace`, Windows `ms-settings:notifications` via `ShellExecuteW`, iOS Settings via UIKit, Android `Settings.ACTION_APP_NOTIFICATION_SETTINGS` via JNI); returns `OpenSettingsError::Unsupported` on Linux, web, and other platforms. Headless runs (`App::headless_runtime`, `--snap`, `--script`, `--tree`, `--html`, `set_headless(true)`, `RUNE_NOTIFY=memory`, or tests) automatically record calls for `take_open_settings_requests()` and return `Ok(())`. |
| `post(&Notification)`, `remove(ids)`, `remove_group(group)` | Posts a notification with an id, title, body, optional group (`Notification::group`), urgency (`Notification::urgency`), string user info, optional `avatar` / `image` attachments (`NotificationImage`), and optional `expires_after(Duration)`, or removes delivered notifications by id or group. On macOS and iOS the first post asks for permission. |
| `delivered(cb)` | Lists the app's currently delivered notifications (`DeliveredNotification { id, group, title }`) across macOS, iOS, Windows, Android, Web, and Linux (in-process tracked). |
| `flush(timeout)` | macOS: waits, for at most `timeout`, until the requests made so far have reached the system; call it before exiting if the app removes notifications as it quits. Returns `true` at once elsewhere. |
| `prepare()` | iOS: installs `UNUserNotificationCenter.delegate` before `App::run` when `on_click` cannot be called until `on_ready`, buffering early/cold-launch taps until `on_click` drains them. Android/Linux: initializes platform notification setup early. **macOS: currently a no-op** (does not install a delegate or buffer clicks; see below). Elsewhere a no-op. |
| `on_click(f)` | Registers `f` to be called with the clicked notification's id and user info; `f` may be invoked from any thread (wake the app's loop from it). On macOS, call it on the main thread before `App::run` if you need a click that launched the app (see below). On iOS, call it (or `prepare()`) before `App::run`; buffered taps drain in FIFO order immediately. On Windows a click reaches the process that posted the toast while it runs. On Linux a click reaches the process that posted while it runs, with the server's XDG activation token in `Click::activation_token()` when it sends one (a Wayland window needs it to take focus). |
| `set_badge(count)`, `clear_badge()` | iOS: sets or clears the app icon's badge count (`UNUserNotificationCenter.setBadgeCount:` on iOS 16+, main-queue `UIApplication.applicationIconBadgeNumber` on iOS 15). Elsewhere returns `false` (use `rune::WindowHandle::set_taskbar` on desktop). |
| `set_click_retention(max)` | Windows: sets the bounded FIFO limit on posted `ToastNotification` handles kept alive for in-process `Activated` click callbacks (default `DEFAULT_CLICK_RETENTION` = 256, clamped to `1..=MAX_CLICK_RETENTION`). Evicted, replaced, and removed toasts detach their `Activated` event tokens. Elsewhere a no-op returning `0`. |
| `Identity::activation(scheme)`, `click_from_url(url)` | Windows: toasts open `<scheme>://notification/<id>?<user info>` when clicked, so a toast left in the notification center starts the app after it quit. `register` points the scheme at the running executable for the user. Hand the links the app receives (`rune::App::on_open_url`, with `rune::single_instance` so a click while it runs reaches the running process) to `click_from_url`, which returns the click for the app's own links. |
| `app_focused()`, `bring_to_front()` | Whether one of the app's windows is in front (skip notifying then), and bringing the frontmost window forward and focusing it, restoring it if minimized, for a click. |

```rust
fn main() {
    let _ = rune_notify::register(&rune_notify::Identity::new("com.example.app", "Example").icon(icon_png));
    rune_notify::on_click(|click| open(click.get("session")));
    // Later, while the window isn't focused:
    rune_notify::post(&rune_notify::Notification::new("n-1", "Response ready").body("Fix the build").info("session", "ses_1"));
}
```

## macOS launch timing and threading

The macOS backend (`src/mac.rs`, `src/mac/delivered.rs`) performs **no** runtime main-thread check (`NSThread.isMainThread` / `MainThreadMarker`) and does **not** dispatch calls onto the main queue.

Requests to `UNUserNotificationCenter` run in order on one serial **background queue** (`src/mac/queue.rs`). The center can block its caller until the system's notification service replies, so on the main thread a stuck service would freeze the app. `remove` therefore returns before the notifications are gone: an app that removes notifications as it quits calls `flush(timeout)` before it exits. Everything else runs on the **calling thread**.

| Call | Runs on (macOS) | Safe off main thread? | Before first frame vs. after (`on_ready`) | Unbundled (`cargo run` / `bundleIdentifier == nil` or path not ending in `.app`) | Callback thread |
| --- | --- | --- | --- | --- | --- |
| `available()` | Calling thread (`NSBundle.mainBundle`, `bundleIdentifier`, `bundlePath`) | Yes (thread-safe Foundation getters; no `UNUserNotificationCenter` call) | Either | Returns `false`; never touches `UNUserNotificationCenter` | — |
| `prepare()` | No-op on macOS (unlike iOS, does not install a delegate or buffer clicks) | Yes (no-op) | No effect; does not capture cold-launch clicks on macOS | No-op | — |
| `on_click(f)` | Calling thread (`Mutex` swap, then `Once` -> `currentNotificationCenter` + `setDelegate:` when `available()`) | **No guarantee** — `rune-notify` adds no thread check or main-queue dispatch; call on the main thread before `App::run` | Call **before `App::run`** (before `applicationDidFinishLaunching:` returns) to receive a click that launched the app; calling later handles only subsequent clicks and may miss the launching click | Stores `f`; does not touch `UNUserNotificationCenter` or install the delegate | `UNUserNotificationCenter`'s delivery queue (not guaranteed main thread; wrapped in `catch_unwind`) |
| `permission(cb)` | Background queue (`currentNotificationCenter` + `getNotificationSettingsWithCompletionHandler:`) | Yes | Either (safe to defer to `on_ready`) | Calls `cb(Permission::Unavailable)` synchronously on the calling thread | `UNUserNotificationCenter`'s completion queue (or calling thread synchronously when `!available()`) |
| `request_permission(cb)`, `request_permission_with_options(opts, cb)` | Background queue (`currentNotificationCenter` + `requestAuthorizationWithOptions:completionHandler:`) | Yes | Either (prompts the user when `NotDetermined`, so typically after launch) | Calls `cb(Permission::Unavailable)` synchronously on the calling thread | `UNUserNotificationCenter`'s completion queue (or calling thread synchronously when `!available()`) |
| `post(&Notification)` | Background queue (`requestAuthorizationWithOptions:completionHandler:`; returns `true` without waiting for it) | Yes; internal generation/category state is mutex-protected, and `addNotificationRequest:` runs on the completion queue | Either (prompts when `NotDetermined`; clicks need `on_click` installed) | Returns `false`; does not touch `UNUserNotificationCenter` | Internal submission runs on `UNUserNotificationCenter`'s completion queue; `expires_after` runs `remove` on libdispatch's `QOS_CLASS_UTILITY` queue |
| `remove(ids)` | Background queue (`removePending…` and `removeDelivered…`; returns without waiting) | Yes; also called from libdispatch's utility queue on expiry | Either | No-op (also no-op when `ids` is empty) | — |
| `remove_group(group)` | Background queue (`getDelivered…` and `getPending…`) | Yes; completion handlers queue the matching removals via `remove` | Either | No-op (also no-op when `group` is empty) | — |
| `flush(timeout)` | Calling thread (waits for the background queue, for at most `timeout`) | Yes; blocks its caller | When the app quits | Returns `true` at once | — |
| `delivered(cb)` | Background queue (`getDeliveredNotificationsWithCompletionHandler:`) | Yes | Either (safe to defer to `on_ready`) | Calls `cb(Vec::new())` synchronously on the calling thread | `UNUserNotificationCenter`'s completion queue (or calling thread synchronously when `!available()` or null center) |
| `app_focused()` | Calling thread (`NSApplication.sharedApplication`, `isActive`, `keyWindow`) | **No** — AppKit main thread only (no internal assertion) | **After launch / AppKit init** (first call touches `NSApplication.sharedApplication`) | Still queries `NSApplication` (not gated on `available()`) | — |
| `bring_to_front()` | Calling thread (`NSApplication.sharedApplication`, `mainWindow`/`windows`, `deminiaturize:`, `makeKeyAndOrderFront:`, `activateIgnoringOtherApps:`) | **No** — AppKit main thread only (no internal assertion; do not call directly from `on_click`) | **After launch / once a window exists** (e.g. from `poll`) | Still queries/activates `NSApplication` (not gated on `available()`) | — |
| `interruptions_allowed()` | Calling thread (lazy `dlopen` of `Intents.framework` + `INFocusStatusCenter.defaultCenter` inside `autoreleasepool`, unless headless) | No internal thread check; reads public `authorizationStatus` and `focusStatus.isFocused` without prompting | Either | Returns `None`; never calls `INFocusStatusCenter` | — |
| `open_settings()` | Calling thread (`NSBundle` + `NSWorkspace.sharedWorkspace.openURL:` inside `autoreleasepool`, unless headless) | No internal thread check; `NSWorkspace.openURL:` is AppKit thread-safe (blocks briefly on handoff) | Either | Not gated on `available()`; falls back to the general Notifications pane when `bundleIdentifier` is absent | — |

Notes:

- **macOS `available()` check:** `UNUserNotificationCenter.currentNotificationCenter` throws an Objective-C exception when run outside a bundled `.app` (for example via `cargo run`). `available()` checks that `NSBundle.mainBundle.bundleIdentifier` is non-null **and** `bundlePath` ends with `.app` so every `UNUserNotificationCenter`-backed call returns early when unbundled. (macOS also requires a signed `.app` to display notifications.)
- **Keep `on_click` lightweight at launch:** On iOS, calling `prepare()` before `App::run` installs the delegate early and buffers early or cold-launch taps in FIFO order until `on_click` drains them. On macOS, `prepare()` is a no-op and clicks arriving with no handler are dropped. To keep startup fast without missing a launch-triggering click, install a small forwarding `on_click` closure (for example pushing into a channel) on the main thread before `App::run`, then replace it later with `on_click(real_handler)` once initialized—the delegate is registered once per process, and `on_click` swaps the stored handler under a mutex.
- **No-op / pure-Rust calls on macOS:** `register`, `adopt`, `set_badge`, `clear_badge`, `set_click_retention`, `serve_activations`, `wait_activation`, `click_from_url`, `click_from_url_with_scheme`, `open_settings_supported`, and `on_permission_change` (which stores the closure without starting an observer on macOS) do not call AppKit or `UNUserNotificationCenter`.

`rune_mac::notify` re-exports this crate.

## Android push services

An app-owned Kotlin or Java service (such as `FirebaseMessagingService`) can build a notification tap `PendingIntent` that routes into `rune_notify::on_click` without loading the Rust library by calling `dev.rune.RuneNotifications.tapIntent(context, activity, id, info)` (shipped with `rune`'s Android host; see [`ANDROID.md`](../../ANDROID.md)). It throws `IllegalArgumentException` if `info` has more than 256 entries, the encoded payload exceeds 64 KiB of UTF-8, or any string contains an unpaired UTF-16 surrogate.
