//! Desktop shell integrations mapped from Electron's main-process APIs:
//! native menus, row context menus, file dialogs, system tray, background notifications,
//! window close/quit consent, placement persistence, and deep links.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune::{
    AppHandle, CloseResponse, FileDialogOptions, Key, KeyEvent, MenuItem, PointerPress, PopupItem,
    PopupMenu, QuitReason, QuitResponse, Shortcut, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec,
    Tx, WindowHandle, WindowPlacement,
};
use rune_notify::{Click, Identity, Notification};

use crate::state::{APP_ID, URL_SCHEME, UnsavedPrompt, WindowSlot, Workspace};

fn with_shortcut(item: MenuItem<Workspace>, accel: &str) -> MenuItem<Workspace> {
    match accel.parse::<Shortcut>() {
        Ok(shortcut) => item.key_equivalent(shortcut),
        Err(_) => item,
    }
}

/// Native application menu bar (`Menu.setApplicationMenu` in Electron).
/// Attached on macOS and on standard OS-decorated Windows windows.
pub(crate) fn native_menu_items() -> Vec<MenuItem<Workspace>> {
    vec![
        with_shortcut(
            MenuItem::new("New Document", |s: &mut Workspace, tx: &mut Tx| {
                s.new_doc(WindowSlot::from_key(tx.window_key()), tx);
            })
            .id("file-new")
            .menu("File"),
            "mod+n",
        ),
        with_shortcut(
            MenuItem::new("Open…", |_: &mut Workspace, tx: &mut Tx| {
                open_files_dialog(tx)
            })
            .id("file-open")
            .menu("File"),
            "mod+o",
        ),
        with_shortcut(
            MenuItem::new("Save", |s: &mut Workspace, tx: &mut Tx| {
                let _ = s.save_active(WindowSlot::from_key(tx.window_key()), tx);
            })
            .id("file-save")
            .menu("File"),
            "mod+s",
        ),
        MenuItem::new("Save As…", |s: &mut Workspace, tx: &mut Tx| {
            save_file_dialog(s, tx)
        })
        .id("file-save-as")
        .menu("File"),
        MenuItem::separator().menu("File"),
        with_shortcut(
            MenuItem::new("Close Window", |s: &mut Workspace, tx: &mut Tx| {
                request_close_from_ui(s, WindowSlot::from_key(tx.window_key()), tx);
            })
            .id("file-close")
            .menu("File"),
            "mod+w",
        ),
        with_shortcut(
            MenuItem::new("Quit Electron Port", |s: &mut Workspace, tx: &mut Tx| {
                request_quit_from_ui(s, tx);
            })
            .id("file-quit")
            .menu("File"),
            "mod+q",
        ),
        MenuItem::new(
            "Focus Secondary Window",
            |s: &mut Workspace, tx: &mut Tx| {
                s.focus_slot(WindowSlot::Secondary, None, tx);
            },
        )
        .id("window-secondary")
        .menu("Window"),
        MenuItem::new(
            "Post Background Notification",
            |s: &mut Workspace, tx: &mut Tx| {
                trigger_background_notification(s, WindowSlot::from_key(tx.window_key()));
            },
        )
        .id("window-notify")
        .menu("Window"),
        MenuItem::new("Check for Updates…", |s: &mut Workspace, _: &mut Tx| {
            s.check_for_updates();
        })
        .id("updates-check")
        .menu("Updates"),
        MenuItem::new("Download Update", |s: &mut Workspace, _: &mut Tx| {
            s.download_update();
        })
        .id("updates-download")
        .menu("Updates"),
        MenuItem::new("Restart to Update", |s: &mut Workspace, tx: &mut Tx| {
            s.request_update_restart(tx);
        })
        .id("updates-restart")
        .menu("Updates"),
    ]
}

/// Keyboard fallback so accelerators also work on Linux where native menu bars are unsupported.
pub(crate) fn on_key(s: &mut Workspace, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let slot = WindowSlot::from_key(tx.window_key());
    match ev.key {
        Key::Command('n') => s.new_doc(slot, tx),
        Key::Command('o') => open_files_dialog(tx),
        Key::Command('s') => {
            let _ = s.save_active(slot, tx);
        }
        Key::Command('w') => request_close_from_ui(s, slot, tx),
        Key::Command('q') => request_quit_from_ui(s, tx),
        _ => return false,
    }
    true
}

pub(crate) fn request_close_from_ui(s: &mut Workspace, slot: WindowSlot, tx: &mut Tx) {
    if s.active_doc(slot).dirty {
        s.prompt = UnsavedPrompt::Close(slot);
    } else {
        tx.close_window();
    }
}

pub(crate) fn request_quit_from_ui(s: &mut Workspace, tx: &mut Tx) {
    if s.unsaved_count() > 0 {
        s.prompt = UnsavedPrompt::Quit;
    } else {
        tx.quit();
    }
}

/// `BrowserWindow` `close` + `preventDefault()` -> `App::on_close_request`.
pub(crate) fn on_close_request(s: &mut Workspace, tx: &mut Tx) -> CloseResponse {
    let slot = WindowSlot::from_key(tx.window_key());
    if s.active_doc(slot).dirty {
        s.prompt = UnsavedPrompt::Close(slot);
        CloseResponse::Defer
    } else {
        CloseResponse::Close
    }
}

/// `app.on('before-quit')` -> `App::on_quit_request_with_reason`.
pub(crate) fn on_quit_request_with_reason(
    s: &mut Workspace,
    reason: QuitReason,
    _tx: &mut Tx,
) -> QuitResponse {
    if reason == QuitReason::SessionEnd {
        return QuitResponse::Quit;
    }
    if s.unsaved_count() > 0 {
        s.prompt = if reason == QuitReason::Update {
            UnsavedPrompt::UpdateRestart
        } else {
            UnsavedPrompt::Quit
        };
        QuitResponse::Defer
    } else {
        QuitResponse::Quit
    }
}

/// Convenience helper for `QuitReason::User` quit-request tests.
#[cfg(test)]
pub(crate) fn on_quit_request(s: &mut Workspace, tx: &mut Tx) -> QuitResponse {
    on_quit_request_with_reason(s, QuitReason::User, tx)
}

/// `app.on('will-quit')` -> `App::on_quit`.
pub(crate) fn on_quit(s: &mut Workspace, _tx: &mut Tx) {
    s.updater.on_quit();
    s.flush_placements_on_quit();
}

/// `BrowserWindow` `move`/`resize` persistence -> `App::on_placement` / `SharedWindowSpec::on_placement`.
pub(crate) fn on_placement(s: &mut Workspace, placement: WindowPlacement, tx: &mut Tx) -> bool {
    s.record_placement(WindowSlot::from_key(tx.window_key()), placement);
    false
}

/// `app.on('open-url')` + `second-instance` -> `App::on_open_url`.
pub(crate) fn on_open_url(s: &mut Workspace, url: &str, tx: &mut Tx) {
    s.open_deep_link(url, tx);
}

/// `dialog.showOpenDialog` -> `Tx::open_files`.
pub(crate) fn open_files_dialog(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Open Documents".into(),
        ..FileDialogOptions::default()
    }
    .filter("Markdown & Text", &["md", "txt"]);
    tx.open_files(
        options,
        |s: &mut Workspace, result, tx: &mut Tx| match result {
            Ok(Some(paths)) => s.open_from_paths(WindowSlot::from_key(tx.window_key()), paths, tx),
            Ok(None) => s.status = "Open dialog cancelled".into(),
            Err(err) => s.status = format!("Open dialog unavailable: {err}"),
        },
    );
}

/// `dialog.showSaveDialog` -> `Tx::save_file`.
pub(crate) fn save_file_dialog(s: &Workspace, tx: &mut Tx) {
    let slot = WindowSlot::from_key(tx.window_key());
    let doc = s.active_doc(slot);
    let options = FileDialogOptions {
        title: "Save Document".into(),
        file_name: Some(format!("{}.md", doc.id)),
        ..FileDialogOptions::default()
    }
    .filter("Markdown", &["md"]);
    tx.save_file(options, |s: &mut Workspace, result, tx: &mut Tx| {
        let slot = WindowSlot::from_key(tx.window_key());
        match result {
            Ok(Some(path)) => {
                let doc = s.active_doc(slot);
                let instance_id = doc.instance_id;
                let job = crate::persistence::DocWriteJob {
                    instance_id,
                    submit_seq: s.save_gate.next_seq(),
                    title: doc.title.clone(),
                    revision: doc.revision,
                    path: path.clone(),
                    contents: doc.body.text.clone(),
                    create_parent: false,
                    explicit_path: Some(path.clone()),
                };
                let title = job.title.clone();
                let revision = job.revision;
                let gate = Arc::clone(&s.save_gate);
                let Some(handle) = s.app_handle.clone() else {
                    match crate::persistence::persist_doc_writes(&gate, vec![job]) {
                        Ok(saved) => {
                            if !saved.is_empty()
                                && let Some(target) =
                                    s.docs.iter_mut().find(|d| d.instance_id == instance_id)
                            {
                                target.path = Some(path.clone());
                                if target.revision == revision {
                                    target.dirty = false;
                                }
                                s.status = format!("Saved \"{title}\" to {}", path.display());
                                s.sync_window_chrome(slot, tx);
                            }
                        }
                        Err((_, write_err)) => s.status = format!("Save failed: {write_err}"),
                    }
                    return;
                };
                s.status = format!("Saving \"{title}\"…");
                if let Err(err) = rune::task::spawn("electron-port save file", move || {
                    let outcome = crate::persistence::persist_doc_writes(&gate, vec![job]);
                    handle.update(move |s: &mut Workspace, tx: &mut Tx| match outcome {
                        Ok(saved) => {
                            if !saved.is_empty()
                                && let Some(target) =
                                    s.docs.iter_mut().find(|d| d.instance_id == instance_id)
                            {
                                target.path = Some(path.clone());
                                if target.revision == revision {
                                    target.dirty = false;
                                }
                            }
                            s.status = format!("Saved \"{title}\" to {}", path.display());
                            s.sync_window_chrome(slot, tx);
                        }
                        Err((_, write_err)) => s.status = format!("Save failed: {write_err}"),
                    });
                }) {
                    eprintln!("electron-port: spawn save failed: {err}");
                }
            }
            Ok(None) => s.status = "Save dialog cancelled".into(),
            Err(err) => s.status = format!("Save dialog unavailable: {err}"),
        }
    });
}

/// `Menu.popup` on a document row -> `Tx::popup_menu` triggered by `El::on_secondary_press`.
pub(crate) fn open_row_context_menu(
    idx: usize,
    slot: WindowSlot,
    press: PointerPress,
    is_dirty: bool,
    can_delete: bool,
    doc_id: String,
    tx: &mut Tx,
) {
    let menu = PopupMenu::new()
        .item(PopupItem::new(
            "open-other",
            format!("Open in {}", slot.other().label()),
        ))
        .item(PopupItem::new("duplicate", "Duplicate"))
        .item(
            PopupItem::new(
                "toggle-dirty",
                if is_dirty {
                    "Mark Saved"
                } else {
                    "Mark Unsaved"
                },
            )
            .checked(is_dirty),
        )
        .item(PopupItem::new("copy-link", "Copy Deep Link"))
        .separator()
        .item(PopupItem::new("delete", "Delete").enabled(can_delete));
    tx.popup_menu(
        menu,
        press,
        move |s: &mut Workspace, picked, tx: &mut Tx| match picked {
            Some("open-other") => {
                s.select_doc(slot.other(), idx, tx);
                s.focus_slot(slot.other(), None, tx);
            }
            Some("duplicate") => s.duplicate_doc(idx, slot, tx),
            Some("toggle-dirty") => s.toggle_dirty(idx, slot, tx),
            Some("copy-link") => {
                let link = [URL_SCHEME, "://open/", doc_id.as_str()].concat();
                s.status = ["Copied ", link.as_str()].concat();
                tx.copy(link);
            }
            Some("delete") => s.delete_doc(idx, slot, tx),
            _ => {}
        },
    );
}

/// `new Notification(...)` from a background task -> `rune::task::spawn` + `rune_notify::post`.
pub(crate) fn trigger_background_notification(s: &mut Workspace, slot: WindowSlot) {
    let doc = s.active_doc(slot);
    let doc_id = doc.id.clone();
    let doc_title = doc.title.clone();
    let quiet = s.quiet_mode;
    let Some(handle) = s.app_handle.clone() else {
        s.status = format!("Notification simulated for \"{doc_title}\" (headless)");
        return;
    };
    s.status = format!("Background task posting notification for \"{doc_title}\"…");
    if let Err(err) = rune::task::spawn("electron-port notify", move || {
        let note = Notification::new(
            ["doc-", doc_id.as_str()].concat(),
            ["Review: ", doc_title.as_str()].concat(),
        )
        .body("Click to focus this document window in Electron Port.")
        .info("doc", doc_id.as_str())
        .sound(!quiet);
        let posted = rune_notify::post(&note);
        handle.update(move |s: &mut Workspace, _: &mut Tx| {
            s.status = if posted {
                format!("Posted OS notification for \"{doc_title}\"")
            } else {
                format!(
                    "Notification unavailable for \"{doc_title}\" (macOS requires a bundled .app)"
                )
            };
        });
    }) {
        eprintln!("electron-port: spawn notify failed: {err}");
    }
}

pub(crate) fn register_notifications() {
    let identity = Identity::new(APP_ID, "Electron Port").activation(URL_SCHEME);
    if let Err(err) = rune_notify::register(&identity) {
        eprintln!("electron-port: notification register skipped: {err}");
    }
}

pub(crate) fn install_notification_click_handler(handle: AppHandle<Workspace>) {
    rune_notify::on_click(move |click: Click| {
        let doc_id = click.get("doc").unwrap_or("welcome").to_owned();
        let token = click.activation_token().map(str::to_owned);
        handle.update(move |s: &mut Workspace, tx: &mut Tx| {
            s.focus_document_from_notification(&doc_id, token.as_deref(), tx);
        });
    });
}

/// `new Tray(...)` -> `Tray::new(TraySpec, ...)`, installed after frame 1 from `App::on_ready`.
pub(crate) fn install_tray(
    handle: AppHandle<Workspace>,
    secondary: WindowHandle,
    quiet: Arc<AtomicBool>,
    tray_slot: Arc<Mutex<Option<Tray>>>,
) {
    let tray_for_cb = Arc::clone(&tray_slot);
    let quiet_for_cb = Arc::clone(&quiet);
    let spec = TraySpec::new(APP_ID, "Electron Port", tray_icon(false))
        .tooltip("Electron Port — click to open main window")
        .menu(tray_menu(false));
    match Tray::new(spec, move |event: TrayEvent| match event {
        TrayEvent::Activate { token } => {
            if let Some(tok) = token {
                handle.activate(tok);
            } else {
                handle.open();
            }
        }
        TrayEvent::Menu(id) => match id.as_str() {
            "show-main" => handle.open(),
            "show-secondary" => secondary.open(),
            "quiet" => {
                let next = !quiet_for_cb.fetch_xor(true, Ordering::Relaxed);
                if let Ok(guard) = tray_for_cb.lock()
                    && let Some(tray) = guard.as_ref()
                {
                    if let Err(err) = tray.set_icon(tray_icon(next)) {
                        eprintln!("electron-port: tray set_icon failed: {err}");
                    }
                    tray.set_menu(tray_menu(next));
                }
                handle.update(move |s: &mut Workspace, _: &mut Tx| {
                    s.quiet_mode = next;
                    s.status = if next {
                        "Quiet mode enabled from tray".into()
                    } else {
                        "Quiet mode disabled from tray".into()
                    };
                });
            }
            "notify" => {
                handle.update(|s: &mut Workspace, tx: &mut Tx| {
                    trigger_background_notification(s, WindowSlot::from_key(tx.window_key()));
                });
            }
            "quit" => handle.quit(),
            _ => {}
        },
        _ => {}
    }) {
        Ok(tray) => {
            *tray_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(tray);
        }
        Err(err) => eprintln!("electron-port: tray unavailable: {err}"),
    }
}

fn tray_menu(quiet: bool) -> Vec<TrayItem> {
    vec![
        TrayItem::action("show-main", "Show Main Window"),
        TrayItem::action("show-secondary", "Show Secondary Window"),
        TrayItem::Separator,
        TrayItem::check("quiet", "Quiet Mode", quiet),
        TrayItem::action("notify", "Post Notification"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ]
}

fn tray_icon(quiet: bool) -> TrayIcon {
    const SIZE: u32 = 32;
    let center = (SIZE as f32 - 1.0) * 0.5;
    let rgb = if quiet {
        [150, 165, 195]
    } else {
        [240, 240, 240]
    };
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let ring = (1.4 - (dist - 9.5).abs()).clamp(0.0, 1.0);
            let dot = if quiet {
                0.0
            } else {
                (3.2 - dist).clamp(0.0, 1.0)
            };
            let alpha = (ring.max(dot) * 255.0).round() as u8;
            let idx = ((y * SIZE + x) * 4) as usize;
            pixels[idx..idx + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
        }
    }
    TrayIcon::rgba(SIZE, SIZE, pixels).template(!quiet)
}
