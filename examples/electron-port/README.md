# electron-port

Desktop migration demo showing how an Electron app's main-process and renderer pieces collapse into one Rune process. See [`ELECTRON.md`](../../ELECTRON.md) for the full Electron-to-Rune feature map and platform caveats.

## Electron APIs replaced in this demo

| Electron API | Rune API | Where in this demo |
| --- | --- | --- |
| Multiple `BrowserWindow`s + `ipcMain` / `ipcRenderer` state sync | `App::shared_window`, `SharedWindowSpec`, `Cx::window_key`, `Tx::window_key` | [`src/main.rs:83`](src/main.rs#L83), [`src/main.rs:98`](src/main.rs#L98), [`src/view.rs:39`](src/view.rs#L39) |
| Window position and size persistence (`bounds` / `move` / `resize`) | `App::window_placement`, `App::on_placement`, `SharedWindowSpec::on_placement`, `rune::prefs::Prefs` | [`src/main.rs:70`](src/main.rs#L70), [`src/main.rs:76`](src/main.rs#L76), [`src/state.rs:451`](src/state.rs#L451), [`src/desktop.rs:140`](src/desktop.rs#L140) |
| `Menu.setApplicationMenu` + accelerators (`CmdOrCtrl+N/O/S/W/Q`) | `MenuItem::new`, `MenuItem::menu`, `MenuItem::key_equivalent`, `App::menu_item`, `AppSpec::on_key` fallback | [`src/desktop.rs:26`](src/desktop.rs#L26), [`src/desktop.rs:84`](src/desktop.rs#L84), [`src/main.rs:79`](src/main.rs#L79) |
| `Menu.popup` (context menu on a list row) | `El::on_secondary_press`, `Tx::popup_menu`, `PopupMenu`, `PopupItem` | [`src/view.rs:149`](src/view.rs#L149), [`src/desktop.rs:202`](src/desktop.rs#L202) |
| `dialog.showOpenDialog` / `dialog.showSaveDialog` | `Tx::open_files`, `Tx::save_file`, `FileDialogOptions` + off-thread I/O via `rune::task::spawn` | [`src/desktop.rs:151`](src/desktop.rs#L151), [`src/desktop.rs:165`](src/desktop.rs#L165), [`src/state.rs:331`](src/state.rs#L331) |
| `new Tray(...)` with checkable item and "Show Window" | `Tray::new`, `TraySpec`, `TrayItem::check`, `TrayItem::action`, `TrayEvent` (installed in `App::on_ready`) | [`src/desktop.rs:287`](src/desktop.rs#L287), [`src/main.rs:124`](src/main.rs#L124) |
| `new Notification(...)` from background work + click routing | `rune::task::spawn`, `rune_notify::register`, `rune_notify::post`, `rune_notify::on_click`, `rune_notify::click_from_url` | [`src/desktop.rs:239`](src/desktop.rs#L239), [`src/desktop.rs:269`](src/desktop.rs#L269), [`src/desktop.rs:276`](src/desktop.rs#L276), [`src/state.rs:415`](src/state.rs#L415) |
| `setAsDefaultProtocolClient` + `open-url` + `second-instance` | `rune::url_schemes`, `rune::single_instance`, `App::on_open_url` (`electronport://open/<id>`) | [`src/main.rs:27`](src/main.rs#L27), [`src/main.rs:30`](src/main.rs#L30), [`src/desktop.rs:146`](src/desktop.rs#L146), [`src/state.rs:399`](src/state.rs#L399) |
| `window-all-closed` / keep running in tray | `App::keep_running`, `SharedWindowSpec::keep_running` | [`src/main.rs:69`](src/main.rs#L69), [`src/main.rs:90`](src/main.rs#L90) |
| `close` + `preventDefault()`, `before-quit`, `will-quit`, `setDocumentEdited` | `App::on_close_request`, `App::on_quit_request`, `App::on_quit`, `Tx::set_document_edited` | [`src/desktop.rs:114`](src/desktop.rs#L114), [`src/desktop.rs:125`](src/desktop.rs#L125), [`src/desktop.rs:135`](src/desktop.rs#L135), [`src/state.rs:219`](src/state.rs#L219) |
| `app.dock.setBadge` / `app.setBadgeCount` | `Taskbar::new().badge(...)`, `WindowHandle::set_taskbar` | [`src/state.rs:225`](src/state.rs#L225), [`src/main.rs:117`](src/main.rs#L117) |
| `clipboard.writeText` | `Tx::copy` | [`src/desktop.rs:230`](src/desktop.rs#L230), [`src/view.rs:193`](src/view.rs#L193) |
| `autoUpdater` (`checkForUpdates`, `downloadUpdate`, `quitAndInstall`) | `rune-update` (`UpdateEngine`, `UpdaterService`, `packaging::build_and_sign_manifest`), `rune::handoff::Handoff`, `App::on_quit_request_with_reason`, `Tx::cancel_quit` | [`src/main.rs`](src/main.rs), [`src/update_demo.rs`](src/update_demo.rs), [`src/desktop.rs`](src/desktop.rs), [`src/view.rs`](src/view.rs) |

## Run interactively

```sh
cargo run -p electron-port
```

- Opens both the `main` and `secondary` windows over one `Workspace` state.
- Moving or resizing either window persists its `WindowPlacement` in `rune::prefs::Prefs` off the UI thread and restores it on the next launch.
- Right-click any document row for a native context menu (`Open in Secondary/Main window`, `Duplicate`, `Mark Unsaved/Saved`, `Copy Deep Link`, `Delete`).
- Click **Notify** to post a notification from a background task.
- Closing either window with unsaved changes opens the confirmation dialog; closing both clean windows keeps the process running in the system tray until **Quit**.
- Click **Check for Updates** in the bottom `rune-update` status bar (or **Updates** menu) to verify a real Ed25519-signed `schema: 1` manifest served from an in-process loopback feed, click **Download** to stream and SHA-256-verify the payload through `UpdaterService`, then click **Restart to Update** with an unsaved document to exercise the `App::on_quit_request_with_reason(QuitReason::Update)` dirty-document consent prompt (**Save & Quit**, **Discard & Quit**, or **Cancel** via `Tx::cancel_quit`).

## Run headlessly

All commands run from the repository root without a display server:

```sh
# List both windows (main and secondary) and registered scenes
cargo run -p electron-port -- --list-windows
cargo run -p electron-port -- --list-scenes

# Snapshot the primary and secondary shared-state windows
cargo run -p electron-port -- --window main --snap target/electron-port-main.png
cargo run -p electron-port -- --window secondary --snap target/electron-port-secondary.png

# Snapshot the unsaved-changes close dialog and deep-link scenes
cargo run -p electron-port -- --scene unsaved-close --snap target/electron-port-unsaved-close.png
cargo run -p electron-port -- --scene unsaved-quit --snap target/electron-port-unsaved-quit.png
cargo run -p electron-port -- --scene deep-link --snap target/electron-port-deep-link.png
cargo run -p electron-port -- --scene update-ready --snap target/electron-port-update-ready.png
cargo run -p electron-port -- --scene update-restart --snap target/electron-port-update-restart.png

# Drive editing, an incoming electronport://open/architecture deep link, and a close request
cargo run -p electron-port -- --script examples/electron-port/scripts/demo.json --frames 30 --tree target/electron-port-tree.json

# Run unit tests
cargo test -p electron-port
```

## Trying features that need a bundle or OS registration

- **macOS notifications (`rune-notify`) and `electronport://` deep links:** macOS requires a `.app` bundle with an `Info.plist` containing `CFBundleIdentifier` (`dev.rune.electron-port`) and a `CFBundleURLTypes` entry for `electronport`. Outside a bundle, `rune_notify::post` returns `false` and `electronport://` links can still be forwarded between unbundled processes via `rune::single_instance`:
  ```sh
  # With one instance already running, forward a deep link to it:
  cargo run -p electron-port -- electronport://open/architecture
  ```
- **Windows notifications and deep links:** `rune_notify::register` registers `dev.rune.electron-port` and the `electronport` activation scheme in `HKCU\Software\Classes` automatically on first interactive launch, so toasts and `start electronport://open/architecture` work directly from `cargo run`.
- **Linux deep links and Dock/launcher badges:** Desktop integration expects a `dev.rune.electron-port.desktop` entry registering `MimeType=x-scheme-handler/electronport;` (`xdg-mime default dev.rune.electron-port.desktop x-scheme-handler/electronport`). Forwarding `electronport://open/architecture` as a CLI argument to a second invocation works directly via `rune::single_instance`'s Unix socket.