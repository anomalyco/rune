# Moving an Electron app to Rune

Porting an Electron desktop application to Rune replaces two layers: the browser UI and the Electron main process (`app`, `BrowserWindow`, `Menu`, `Tray`, `Notification`, `dialog`, `clipboard`, `shell`, `globalShortcut`, `powerMonitor`, `safeStorage`).

Rune covers most of an Electron main process directly in Rust. Start with [`examples/electron-port`](examples/electron-port) for a working desktop app that wires shared-state multi-window editing, restored window geometry, native menus, context menus, tray items, background notifications, deep links, unsaved-changes prompts, and taskbar badges together.

## One process instead of main + renderer

Electron splits an app across a Node main process and one or more Chromium renderer processes connected by `ipcMain`, `ipcRenderer`, `contextBridge`, and preload scripts.

Rune runs one native process:

- **Direct state mutations replace IPC:** UI event handlers (`El::on_press`, `El::on_edit`, `App::on_key`, `MenuItem`, `Tx::popup_menu`, `App::on_open_url`) run on the UI thread with `&mut S` and `&mut Tx`. There is no serialization boundary, preload script, or channel registry.
- **Shared-state multi-window:** Register secondary windows with [`App::shared_window`](crates/rune/src/app.rs) (or open them dynamically with [`Tx::open_shared_window`](crates/rune-el/src/el/tx/window.rs) / [`AppHandle::open_shared_window`](crates/rune-host/src/app/handle.rs) using [`SharedWindowSpec<S>`](crates/rune-host/src/window/spec/shared.rs)). Mutating `S` in any window automatically marks every sibling window dirty and wakes it for the next frame. Read `Cx::window_key()` / `Tx::window_key()` (or `App::turn_scope_with_key`) to distinguish per-window view state.
- **Independent-state multi-window:** When windows own separate state types (for example, a main notes window and a floating launcher panel), use [`rune::run_windows`](crates/rune-devtools/src/tooling.rs), [`App::window`](crates/rune/src/app.rs), or [`rune::open_window`](crates/rune-host/src/window/spec/erased.rs) and communicate across windows with `AppHandle<T>::update`.
- **Background work reaches the UI without blocking frames:** Keep filesystem I/O, network requests, credential store calls, and slow startup work off the UI thread. Start post-launch work from [`App::on_ready`](crates/rune-host/src/app/hooks.rs) (after frame 1), run work on [`rune::task::spawn`](crates/rune-core/src/task.rs) (or [`rune::Latest`](crates/rune/src/lib.rs) for latest-wins async requests), and push state updates back with [`AppHandle::update`](crates/rune-host/src/app/handle.rs) or `AppHandle::update_if`. Land initial launch data with `tx.instant()` so startup stays still. For 60–120 Hz streams that should not rebuild `view`, write directly to `Live<T>` or `LiveText`.

### Electron IPC vs. Rune background task

Electron (`preload.js` + `main.js`):

```js
// Renderer
const text = await window.api.readFile(path);

// Main
ipcMain.handle('fs:read', async (_event, path) => fs.promises.readFile(path, 'utf8'));
```

Rune (single process, no IPC bridge):

```rust,ignore
// Inside a UI handler (`&mut State`, `&mut Tx`)
let handle = state.app_handle.clone();
if let Err(err) = rune::task::spawn("read file", move || {
    let result = std::fs::read_to_string(&path);
    handle.update(move |s, _| {
        s.apply_loaded_file(path, result);
    });
}) {
    eprintln!("read task failed: {err}");
}
```

## Electron-to-Rune feature map

Verified against Rune `dev`. Each `partial` or `missing` row notes its platform caveats and tracking issue (or scope).

| Electron API | Rune API | Status | Notes, platform caveats & examples |
| --- | --- | --- | --- |
| `BrowserWindow`, multiple windows | [`App::shared_window`](crates/rune/src/app.rs), [`SharedWindowSpec`](crates/rune-host/src/window/spec/shared.rs), [`Tx::open_shared_window`](crates/rune-el/src/el/tx/window.rs), [`rune::run_windows`](crates/rune-devtools/src/tooling.rs), [`rune::open_window`](crates/rune-host/src/window/spec/erased.rs) | exists | Shared state or independent state per window. Examples: [`electron-port`](examples/electron-port), [`launcher`](examples/launcher). |
| Frameless windows, `titleBarOverlay`, `trafficLightPosition` | [`App::titlebar`](crates/rune-host/src/app/options/window_policy.rs), [`Titlebar`](crates/rune-el/src/window/titlebar.rs), `Cx::chrome_insets`, `El::window_drag`, `El::window_resize`, `WindowOptions::borderless`, `WindowBackdrop` | exists | Custom titlebar keeps Windows resize edges, Aero Snap, and snap layouts. Note: on Windows, `App::titlebar` / borderless windows do not attach a Win32 menu bar. Examples: [`settings`](examples/settings), [`launcher`](examples/launcher). |
| Window position, size & state persistence | [`App::on_placement`](crates/rune-host/src/window/placement.rs), [`App::window_placement`](crates/rune-host/src/window/placement.rs), [`SharedWindowSpec::on_placement`](crates/rune-host/src/window/spec/shared.rs), [`WindowHandle::placement`](crates/rune-host/src/window/handle.rs), `MacWindowOptions::restorable_state`, [`App::on_window_geometry`](crates/rune-host/src/window/geometry.rs) | exists | Uses logical points on macOS, physical desktop pixels + `restore` rect on Windows/X11, and logical size on Wayland (compositor owns position). Persist via `rune::prefs::Prefs` off the UI thread. Example: [`electron-port`](examples/electron-port). |
| `window-all-closed`, `before-quit`, `will-quit`, `app.quit`, `app.relaunch` | [`App::keep_running`](crates/rune-host/src/app/run.rs), [`App::windowless`](crates/rune-host/src/app/run.rs), `App::release_gpu_when_closed`, [`App::on_quit_request`](crates/rune-host/src/app/quit_request.rs), `App::on_quit_request_with_reason`, [`App::on_quit`](crates/rune-host/src/app/hooks.rs), [`App::on_quit_cleanup`](crates/rune-host/src/app/quit_request.rs), `App::on_reopen`, `Tx::quit`, `Tx::relaunch` | exists | `on_quit_request` intercepts macOS Quit (⌘Q, Dock, logout/shutdown); Windows/Linux per-window closes use `on_close_request`. Examples: [`electron-port`](examples/electron-port), [`background`](examples/background), [`launcher`](examples/launcher). |
| `close` + `preventDefault()`, `setDocumentEdited`, `setRepresentedFilename` | [`App::on_close_request`](crates/rune-host/src/app/hooks.rs) → `CloseResponse`, [`SharedWindowSpec::on_close_request`](crates/rune-host/src/window/spec/shared.rs), [`Tx::set_document_edited`](crates/rune-el/src/el/tx/window.rs), [`Tx::set_represented_file`](crates/rune-el/src/el/tx/window.rs), `MacWindowOptions::represented_file` | exists | `set_document_edited` and `set_represented_file` drive macOS titlebar proxy icons and unsaved dots (no-op off macOS). Examples: [`electron-port`](examples/electron-port), [`launcher`](examples/launcher). |
| `Menu.setApplicationMenu`, accelerators, roles | [`MenuItem`](crates/rune/src/native_menu/mod.rs), [`App::menu_item`](crates/rune/src/native_menu/mod.rs), [`AppHandle::set_menu`](crates/rune/src/native_menu/mod.rs), `Shortcut`, `AboutPanel` | partial | Native menus work on macOS and on standard OS-decorated Windows windows (`!borderless && App::titlebar` unset). Linux and web return `MenuError::Unsupported`; pair with `AppSpec::on_key` for cross-platform shortcuts. Linux native menus tracked in [#5273](https://github.com/anomalyco/rune/issues/5273). Examples: [`electron-port`](examples/electron-port), [`settings`](examples/settings). |
| `Menu.popup` (context menus) | [`Tx::popup_menu`](crates/rune/src/popup_menu/mod.rs), `PopupMenu`, `PopupItem`, [`El::on_secondary_press`](crates/rune-el/src/el/handlers/press_drag.rs), `popup_menu_supported`, `App::on_field_menu` | partial | Native menus on macOS (`NSMenu`) and Windows (`TrackPopupMenuEx`). On Linux and web, `popup_menu_supported()` is `false` and the callback receives `None` so apps can render an in-window menu. Headless scripts answer with `menu-pick` / `menu-cancel`. Examples: [`electron-port`](examples/electron-port), [`kit-gallery`](examples/kit-gallery). |
| `Tray` | [`Tray::new`](crates/rune/src/tray.rs), `TraySpec`, `TrayItem::action` / `check` / `submenu`, `TrayIcon`, `TrayEvent` | exists | macOS `NSStatusItem`, Windows `Shell_NotifyIcon`, Linux StatusNotifierItem + `com.canonical.dbusmenu` (`dbus` feature; GNOME needs an extension). Construct on the main thread (for example inside `App::on_ready`). Examples: [`electron-port`](examples/electron-port), [`background`](examples/background). |
| `Notification` | [`rune_notify::register`](crates/rune-notify/src/lib.rs) / `adopt`, `Notification`, `rune_notify::post`, `on_click`, `request_permission`, `click_from_url`, `remove` | exists | macOS requires a bundled `.app` (`UNUserNotificationCenter`); Windows uses Toast notifications under `AppUserModelID`; Linux uses XDG Notification portal (Flatpak) or `org.freedesktop.Notifications`. Example: [`electron-port`](examples/electron-port). |
| `setAsDefaultProtocolClient`, `open-url`, `second-instance` | [`rune::url_schemes`](crates/rune-shell/src/open_url/instance.rs), [`rune::single_instance`](crates/rune-shell/src/open_url/instance.rs), `rune::release_instance`, [`App::on_open_url`](crates/rune-host/src/app/hooks.rs), [`AppHandle::register_url_scheme`](crates/rune-shell/src/open_url/scheme/mod.rs) | partial | Receiving links and single-instance forwarding work on desktop. Runtime claiming (`register_url_scheme`) works on bundled macOS 12+ and Windows `HKCU`, and returns `UrlSchemeError::Unsupported` on Linux and unbundled macOS. Linux runtime claim tracked in [#5273](https://github.com/anomalyco/rune/issues/5273). Example: [`electron-port`](examples/electron-port). |
| File associations, `open-file` | [`App::on_open_files`](crates/rune-host/src/app/hooks.rs), [`rune bundle --file-type`](crates/rune-cli/README.md) | partial | Receiving OS-opened files works on macOS (`'odoc'`) and Linux (`file://` args / D-Bus `Open`), and `rune bundle` declares document types in macOS `Info.plist` (`CFBundleDocumentTypes` and `UTExportedTypeDeclarations`), Windows MSIX `AppxManifest.xml`, and Linux `.desktop` (`MimeType` + `update-desktop-database` hooks). Windows `open-file` forwarding remains tracked in [#5273](https://github.com/anomalyco/rune/issues/5273). Example: [`drop-files`](examples/drop-files). |
| `app.dock.setBadge`, `setBadgeCount`, `win.setProgressBar`, `flashFrame`, `dock.bounce` | [`Taskbar`](crates/rune/src/taskbar.rs), `TaskbarProgress`, [`WindowHandle::set_taskbar`](crates/rune-host/src/window/handle.rs), [`WindowHandle::flash`](crates/rune-host/src/window/handle.rs) | partial | Count badges and attention/flash work across macOS, Windows, and Linux (`com.canonical.Unity.LauncherEntry`). `TaskbarProgress` renders on Windows and Linux, not on the macOS Dock yet (tracked in [#5273](https://github.com/anomalyco/rune/issues/5273)). Example: [`electron-port`](examples/electron-port). |
| `app.setJumpList`, `setUserTasks` | [`rune::jump_list`](crates/rune/src/jump_list.rs) (`JumpList`, `JumpItem`, `rune::set_jump_list`) | exists | Windows taskbar Jump List and macOS Dock menu; Linux launcher actions live statically in `.desktop`. |
| `globalShortcut` | [`App::global_shortcut`](crates/rune/src/shortcuts/mod.rs), `global_shortcut_named`, `global_shortcut_hold`, `Shortcut` | exists | macOS, Windows, Linux X11, and Wayland GlobalShortcuts portal. Example: [`launcher`](examples/launcher). |
| `clipboard` | [`Tx::copy`](crates/rune-el/src/clipboard/tx.rs), `Tx::copy_rich`, `Tx::copy_then`, `ClipboardContent`, `SecretCopy`, `App::on_clipboard_change` (backed by [`rune-transfer`](crates/rune-transfer/src/lib.rs)) | exists | Plain text, HTML, RTF, images, files, expiring local-only secrets, and opt-in clipboard change notifications. Example: [`rich-clipboard`](examples/rich-clipboard). |
| File drag-in, `webContents.startDrag` | [`El::on_drop_files`](crates/rune-el/src/el/drop.rs), `El::accepts_drag`, [`El::drag_out`](crates/rune-el/src/el/handlers/press_drag.rs), `DragItem`, `PromisedFile` ([`rune-transfer`](crates/rune-transfer/src/lib.rs)) | exists | Inbound drops and outbound file/MIME/promised drags across macOS, Windows, Wayland, and X11. Examples: [`drop-files`](examples/drop-files), [`drag-out`](examples/drag-out). |
| `dialog.showOpenDialog`, `showSaveDialog`, `showMessageBox` | [`Tx::open_file`](crates/rune/src/file_dialog.rs), `Tx::open_files`, `Tx::open_folder`, `Tx::save_file`, `Tx::pick_file`, `FileDialogOptions` (`native-file-dialog` feature), [`MessageDialog`](crates/rune/src/message_dialog.rs) | exists | Non-blocking file pickers on macOS, Windows, Linux XDG portal, web, iOS, and Android; modal OS alerts via `MessageDialog`. Examples: [`electron-port`](examples/electron-port), [`drop-files`](examples/drop-files). |
| `shell.openExternal`, `openPath`, `showItemInFolder` | [`Tx::open_url`](crates/rune-el/src/el/tx/window.rs), [`Tx::open_path`](crates/rune/src/open_path.rs), [`Tx::reveal_path`](crates/rune/src/open_path.rs), `rune::open_path`, `rune::reveal_path` | exists | `open_url` validates `http:`, `https:`, and `mailto:` schemes; path opens execute off the UI thread. Example: [`drop-files`](examples/drop-files). |
| `nativeTheme` | `ColorScheme`, `App::color_scheme`, `Tx::set_color_scheme`, [`Cx::system_dark`](crates/rune-el/src/runtime/cx.rs), `Cx::accent` | exists | Follows OS appearance or overrides per app/window. Example: [`settings`](examples/settings). |
| `powerMonitor`, `powerSaveBlocker` | [`App::on_power`](crates/rune-host/src/app/hooks.rs), `PowerEvent`, [`App::keep_awake`](crates/rune-host/src/app/options/window_policy.rs), `WindowHandle::set_keep_awake` | exists | Reports suspend/wake and session lock/unlock events; prevents display/system idle sleep. |
| `setLoginItemSettings`, `safeStorage` / keytar | [`rune::login_item`](crates/rune/src/login_item.rs) (`login_item_status`, `set_login_item`), [`rune::credentials`](crates/rune/src/credentials.rs) (`Credentials::system`) | exists | macOS `SMAppService` / Keychain, Windows `Run` registry / Credential Manager, Linux XDG autostart / Secret Service (`dbus`). Always call off the UI thread. Example: [`settings`](examples/settings). |
| `webContents.print` | [`rune::print`](crates/rune/src/print.rs) (`PrintJob`, `print_pdf`, `print_pixels`, `print_pages`, `encode_pages_to_pdf`) | exists | Native print dialogs on macOS, Windows, Linux (XDG Print portal / `lp`), and web, plus built-in multi-page PDF 1.4 encoding. |
| IPC (`ipcMain`, `ipcRenderer`, `contextBridge`) | Single process: `&mut S`, [`AppHandle::update`](crates/rune-host/src/app/handle.rs) / `update_if` / `wake`, `Latest`, `rune::task::spawn` | by design | No main/renderer process split or serialization layer. |
| Preload scripts, Node APIs | Rust `std` and crates | n/a | Call Rust libraries directly; keep blocking I/O off the UI thread. |
| `<webview>`, `WebContentsView` | [`El::native_view`](crates/rune/src/native_view/mod.rs), `NativeView` | partial | Hosts app-owned `NSView` (macOS), `UIView` (iOS), or `HWND` (Windows) in Rune's layout; the app brings its own webview (`WKWebView`, WebView2) and JS bridge. No Linux backend or bundled webview example yet; tracked in [#412](https://github.com/anomalyco/rune/issues/412). |
| `crashReporter` | [`App::recover_panics`](crates/rune-host/src/app/hooks.rs), `App::recover_panics_with`, `App::on_panic` | partial | Catches Rust unwind panics inside views/handlers and shows a recovery view. Native crash capture (signals, SEH, minidumps, upload) is not built in; integrate a Rust crash reporter (e.g. Sentry / `crash-handler`) or track in [#5273](https://github.com/anomalyco/rune/issues/5273). |
| `autoUpdater` | [`rune-update`](crates/rune-update/src/lib.rs) (`UpdateEngine`, `UpdaterService`, `StaticJsonFeed`, `GitHubReleasesFeed`, `ElectronYamlFeed`, `packaging`), [`rune::handoff`](crates/rune/src/handoff/mod.rs), [`App::on_quit_request_with_reason`](crates/rune-host/src/app/quit_request.rs) | exists | Cross-OS atomic self-updater (macOS `.app` APFS CoW + kqueue/posix_spawn, Windows TxF/plain/thin-launcher + Authenticode, Linux AppImage/Unpacked overlapped handoff), Ed25519 manifest signing, dual-magic binary deltas, and dirty-document quit consent before relaunch. Example: [`electron-port`](examples/electron-port). Downstream consumer validation tracked in [#6142](https://github.com/anomalyco/rune/issues/6142). |
| `electron-builder` / Forge (bundles, signing, notarization, installers) | [`rune bundle`](crates/rune-cli/README.md) (`--format`, `--sign-identity`, `--notarize`, `--sign`, `[bundle]`, `[package.metadata.rune.bundle]`) | exists | Builds deterministic, signed desktop packages for macOS (`.app`, `.app.zip`, `.dmg`, `Info.plist`, hardened-runtime `codesign`, `notarytool` + `stapler`), Windows (portable dir, `.zip`, MSIX `AppxManifest.xml`, `signtool`), and Linux (FHS dir, `.tar.gz`, pure-Rust `.deb`, `.desktop`, AppImage) plus `<stem>.bundle.json` SHA-256/BLAKE3 receipts. |

## Packaging and what needs a bundle

Most desktop APIs (multi-window, placement restoration, native menus, context menus, tray icons, file dialogs, clipboard, drag-and-drop, global shortcuts, power events, taskbar badges) run directly from `cargo run`. Several OS features require platform packaging or registration:

- **macOS (`.app` bundle + `Info.plist`):** `rune-notify` (`UNUserNotificationCenter`), `AppHandle::register_url_scheme`, `CFBundleURLTypes` custom URL schemes, `CFBundleDocumentTypes` file associations, and `SMAppService` login items require a signed `.app` bundle. Run `rune bundle` (with `--scheme`, `--file-type`, `--usage`, `--sign-identity`, `--notarize`) to assemble, sign, and notarize `.app` / `.app.zip` / `.dmg` packages; for fast local macOS iteration, `scripts/mac-app` also swaps a rebuilt binary into a `.app` bundle in place.
- **Windows (`AppUserModelID` + registry/installer):** `rune_notify::register` writes per-user `HKCU\Software\Classes\AppUserModelId\<id>` and optional activation URL scheme entries automatically during development; `rune bundle` packages portable directories, `.zip` archives, and signed MSIX (`AppxManifest.xml` + `makeappx` + `signtool`) packages with protocol/file-type associations. Packaged installers should call `rune_notify::adopt` at startup and strip `__COMPAT_LAYER` when launching from a `*-setup.exe` installer.
- **Linux (`.desktop` entry + D-Bus):** Launcher badges (`com.canonical.Unity.LauncherEntry`), desktop notifications, file associations (`%U`), URL schemes (`x-scheme-handler/<scheme>`), and `DBusActivatable` single-instance activation expect `<app-id>.desktop` matching `rune::set_app_id`; `rune bundle` generates injection-safe `<app-id>.desktop` entries inside FHS directories, `.tar.gz`, pure-Rust `.deb` packages (with `update-desktop-database` hooks), and AppImage bundles.

## Memory and startup footprint

Moving off Electron removes the Chromium browser process, GPU/utility helper processes, and V8 isolates: a Rune app ships as one native binary and runs one process.

Measured private working set on Windows 11 from [`examples/hello-floor`](examples/hello-floor/README.md) (one window with text, read after 8 seconds):

| Configuration | Intel Iris Xe | NVIDIA RTX 3080 Ti | Notes |
| --- | --: | --: | --- |
| `RUNE_CPU_FIRST=only` (`CpuFirst::Only`) | **9.5 MB** | **9.7 MB** | CPU painter only; no D3D12 device created. |
| Default GPU window (Direct3D 12) | **22.2 MB** | **69.6 MB** | Bare frameworkless D3D12 frame takes 5.4 MB (Intel) / 60.2 MB (RTX); Rune's own share is ~9.4–16.8 MB. |

Key levers for keeping migrated desktop apps fast and lean (see [Launching fast](crates/rune/README.md#launching-fast)):

- **Fast first frame:** Call `rune::prewarm_gpu()` at the start of `main` on macOS. On Windows and Linux, opaque windows default to `CpuFirst::Auto`, painting frame 1 immediately on the CPU while initializing the GPU in the background.
- **Defer non-visual work:** Install tray icons (`Tray::new`), read login-item status, load persisted files, and start background polling inside `App::on_ready` (after frame 1) instead of blocking `main`.
- **Zero-GPU idle for tray apps:** Pair `App::keep_running()` with `App::release_gpu_when_closed()` so an app idling in the tray with all windows closed drops its GPU device and surfaces until reopened.
- **Automatic rest trimming:** Idle Rune windows draw zero frames and automatically release spare layouts, images, and GPU targets after 10 seconds of rest.

## Follow-ups tracked in #5273 and #412

The remaining gaps compared to a full Electron toolchain are tracked in [#5273](https://github.com/anomalyco/rune/issues/5273) (native crash dumps, Linux native menus and runtime URL scheme claiming, and macOS Dock progress bars), [#6142](https://github.com/anomalyco/rune/issues/6142) (downstream `rune-update` rollout validation), and [#412](https://github.com/anomalyco/rune/issues/412) (Linux `native_view` and an embedded webview example).