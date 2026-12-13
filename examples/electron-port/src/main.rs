//! Electron-to-Rune desktop port demo: two shared-state document windows with restored geometry,
//! native menu bar + row context menu, file dialogs, system tray, background notifications,
//! `electronport://open/<id>` deep links with single-instance routing, `rune-update` auto-update
//! and `rune::handoff` startup hygiene, unsaved-changes close/quit consent, and a Dock / taskbar
//! unsaved badge.

#![forbid(unsafe_code)]

mod desktop;
mod loopback_feed;
mod persistence;
mod state;
#[cfg(test)]
mod tests;
mod update_demo;
mod view;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune::prefs::Prefs;
use rune::{App, AppSpec, SharedWindowSpec, Tray, Tx, WindowHandle};

use state::{
    APP_ID, SECONDARY_WINDOW_KEY, URL_SCHEME, UnsavedPrompt, WindowSlot, Workspace, load_placement,
};

fn main() {
    rune::handoff::Handoff::new().init();

    let headless = rune::is_headless();
    rune::set_app_id(APP_ID);
    rune::url_schemes([URL_SCHEME]);

    if !headless {
        if !rune::single_instance(APP_ID) {
            return;
        }
        desktop::register_notifications();
    }

    let prefs = if headless {
        Prefs::memory()
    } else {
        Prefs::open(APP_ID)
    };
    let main_placement = load_placement(&prefs, WindowSlot::Main);
    let secondary_placement = load_placement(&prefs, WindowSlot::Secondary);
    let prefs = Arc::new(Mutex::new(prefs));

    let spec = AppSpec::<Workspace> {
        min_size: Some((560.0, 380.0)),
        on_key: Some(desktop::on_key),
        scenes: &[
            ("default", |_: &mut Workspace| {}),
            ("unsaved-close", |s: &mut Workspace| {
                s.docs[0].dirty = true;
                s.prompt = UnsavedPrompt::Close(WindowSlot::Main);
                s.status = "Unsaved changes in Migration checklist".into();
            }),
            ("unsaved-quit", |s: &mut Workspace| {
                s.docs[0].dirty = true;
                s.docs[1].dirty = true;
                s.prompt = UnsavedPrompt::Quit;
                s.status = "2 unsaved documents before quit".into();
            }),
            ("deep-link", |s: &mut Workspace| {
                s.open_deep_link_state("architecture");
            }),
            ("update-ready", |s: &mut Workspace| {
                s.updater.set_scene_ready();
                s.status = "Update v0.2.0 staged & verified — ready to restart".into();
            }),
            ("update-restart", |s: &mut Workspace| {
                s.docs[0].dirty = true;
                s.updater.set_scene_awaiting_quit();
                s.prompt = UnsavedPrompt::UpdateRestart;
                s.status =
                    "Restart to Update paused by on_quit_request (1 unsaved document)".into();
            }),
        ],
        ..AppSpec::new(
            "Electron Port",
            (760.0, 500.0),
            Workspace::default_for_scene,
            view::view,
        )
    };

    let mut base = App::new(spec)
        .keep_running()
        .on_placement(desktop::on_placement)
        .on_close_request(desktop::on_close_request)
        .on_quit_request_with_reason(desktop::on_quit_request_with_reason)
        .on_quit(desktop::on_quit)
        .on_open_url(desktop::on_open_url);
    if let Some(saved) = main_placement {
        base = base.window_placement(saved);
    }

    let mut app = desktop::native_menu_items()
        .into_iter()
        .fold(base, App::menu_item);

    let mut sec_spec = SharedWindowSpec::new(
        SECONDARY_WINDOW_KEY,
        "Secondary Document — Electron Port",
        (660.0, 460.0),
        view::view,
    )
    .min_size((480.0, 360.0))
    .keep_running()
    .on_key(desktop::on_key)
    .on_close_request(desktop::on_close_request)
    .on_placement(desktop::on_placement);
    if let Some(saved) = secondary_placement {
        sec_spec = sec_spec.window_placement(saved);
    }

    let secondary_handle = app.shared_window(sec_spec);
    let app_handle = app.handle();

    if !headless {
        desktop::install_notification_click_handler(app_handle.clone());
    }

    let tray_slot: Arc<Mutex<Option<Tray>>> = Arc::new(Mutex::new(None));
    let tray_installed = Arc::new(AtomicBool::new(false));
    let quiet_flag = Arc::new(AtomicBool::new(false));

    let init_handle = app_handle.clone();
    let init_secondary = secondary_handle.clone();
    let win_handle = app_handle.clone();
    let ready_handle = app_handle.clone();
    let ready_secondary = secondary_handle.clone();
    let ready_tray = Arc::clone(&tray_slot);

    app.init(move || {
        let mut ws = Workspace::new(prefs, main_placement, secondary_placement);
        ws.updater.attach(init_handle.clone());
        ws.app_handle = Some(init_handle);
        ws.secondary_window = Some(init_secondary);
        ws
    })
    .on_window(move |window: &WindowHandle| {
        let win = window.clone();
        win_handle.update(move |s: &mut Workspace, tx: &mut Tx| {
            s.main_window = Some(win);
            s.sync_window_chrome(WindowSlot::Main, tx);
        });
    })
    .on_ready(move |_: &WindowHandle| {
        rune::handoff::signal_ready();
        if !headless && !tray_installed.swap(true, Ordering::AcqRel) {
            desktop::install_tray(
                ready_handle.clone(),
                ready_secondary.clone(),
                Arc::clone(&quiet_flag),
                Arc::clone(&ready_tray),
            );
        }
    })
    .run();

    drop(tray_slot.lock().unwrap_or_else(|e| e.into_inner()).take());
}
