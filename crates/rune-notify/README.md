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
| `open_settings()`, `open_settings_supported()` | Opens the system notification settings page for the app (macOS 13+ System Settings › Notifications › `<app>` via `NSWorkspace`, Windows `ms-settings:notifications` via `ShellExecuteW`, iOS Settings via UIKit); returns `OpenSettingsError::Unsupported` on Linux, web, and other platforms. Headless runs (`App::headless_runtime`, `--snap`, `--script`, `--tree`, `--html`, `set_headless(true)`, `RUNE_NOTIFY=memory`, or tests) automatically record calls for `take_open_settings_requests()` and return `Ok(())`. |
| `post(&Notification)`, `remove(ids)`, `remove_group(group)` | Posts a notification with an id, title, body, optional group (`Notification::group`), urgency (`Notification::urgency`), string user info, optional `avatar` / `image` attachments (`NotificationImage`), and optional `expires_after(Duration)`, or removes delivered notifications by id or group. On macOS and iOS the first post asks for permission. |
| `delivered(cb)` | Lists the app's currently delivered notifications (`DeliveredNotification { id, group, title }`) across macOS, iOS, Windows, Android, Web, and Linux (in-process tracked). |
| `prepare()` | iOS: installs `UNUserNotificationCenter.delegate` before `App::run` when `on_click` cannot be called until `on_ready`, buffering early/cold-launch taps until `on_click` drains them. Elsewhere a no-op. |
| `on_click(f)` | Calls `f` with the clicked notification's id and user info, from any thread. Install it at launch (or call `prepare()` before `App::run` on iOS). On iOS any taps buffered before `on_click` drain in FIFO order immediately. On Windows a click reaches the process that posted the toast while it runs. On Linux a click reaches the process that posted while it runs, with the server's XDG activation token in `Click::activation_token()` when it sends one (a Wayland window needs it to take focus). |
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

`rune_mac::notify` re-exports this crate.
