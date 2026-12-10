//! `Native`: the tray's handle to its live status item; every setter hops to the main queue.

use std::rc::Rc;
use std::sync::{Arc, Mutex, atomic::Ordering};

use objc2::MainThreadMarker;
use objc2_app_kit::NSStatusBar;

use super::super::{Handler, TrayError, TrayIcon, TrayItem, TraySpec};
use super::menu::{make_image, validate_icon_layout};
use super::registry::{
    apply_accessibility, apply_highlighted, apply_icon, apply_menu, apply_title, apply_tooltip,
    live_entry, refresh_rect, remove_item,
};
use super::status_item::SystemStatusItem;
use super::{
    Model, NEXT_ID, accessibility_label, alloc_button_target, install_native, valid_thickness,
};

pub(in crate::tray) struct Native {
    pub(super) id: u64,
    pub(super) model: Arc<Mutex<Model>>,
}

impl Native {
    pub(in crate::tray) fn new(spec: TraySpec, on_event: Handler) -> Result<Self, TrayError> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            TrayError::Backend("macOS tray must be created on the main thread".into())
        })?;
        let bar = NSStatusBar::systemStatusBar();
        let thickness = valid_thickness(bar.thickness());
        let label = accessibility_label(&spec).to_owned();
        let image = make_image(&spec.icon, thickness, &label)?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let model = Arc::new(Mutex::new(Model::from_spec(spec, thickness, label)));
        let target = alloc_button_target(mtm, id, model.clone(), on_event);
        let host = Rc::new(SystemStatusItem::new(mtm, bar, &target)?);
        Ok(install_native(mtm, id, model, target, host, &image))
    }

    pub(in crate::tray) fn set_menu(&self, menu: Vec<TrayItem>) {
        let should_sync = {
            let mut m = self.model.lock().unwrap_or_else(|e| e.into_inner());
            m.menu = menu;
            m.menu_on_primary_click
        };
        if !should_sync {
            return;
        }
        let id = self.id;
        if let Some(mtm) = MainThreadMarker::new() {
            apply_menu(id, mtm);
        } else {
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    apply_menu(id, mtm);
                }
            });
        }
    }

    pub(in crate::tray) fn set_tooltip(&self, tooltip: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).tooltip = tooltip;
        let id = self.id;
        if MainThreadMarker::new().is_some() {
            apply_tooltip(id);
        } else {
            crate::platform::main_queue::on_main(move || apply_tooltip(id));
        }
    }

    pub(in crate::tray) fn set_accessibility_label(&self, label: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).accessibility_label = label;
        let id = self.id;
        if MainThreadMarker::new().is_some() {
            apply_accessibility(id);
        } else {
            crate::platform::main_queue::on_main(move || apply_accessibility(id));
        }
    }

    pub(in crate::tray) fn set_icon(&self, icon: TrayIcon) -> Result<(), TrayError> {
        let thickness = self.model.lock().unwrap_or_else(|e| e.into_inner()).thickness;
        validate_icon_layout(&icon, thickness)?;
        self.model.lock().unwrap_or_else(|e| e.into_inner()).icon = icon;
        let id = self.id;
        if let Some(mtm) = MainThreadMarker::new() {
            apply_icon(id, mtm)
        } else {
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    apply_icon(id, mtm).ok();
                }
            });
            Ok(())
        }
    }

    pub(in crate::tray) fn set_icon_name(&self, _name: String) {}

    pub(in crate::tray) fn set_title(&self, title: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).title = title;
        let id = self.id;
        if let Some(mtm) = MainThreadMarker::new() {
            apply_title(id, mtm);
        } else {
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    apply_title(id, mtm);
                }
            });
        }
    }

    pub(in crate::tray) fn set_highlighted(&self, highlighted: bool) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).highlighted = highlighted;
        let id = self.id;
        // From a tray callback this runs inside the button's click tracking, which unhighlights
        // the button when it ends; applying the model's latest value on the next main-queue turn
        // lands after that.
        if MainThreadMarker::new().is_some() {
            apply_highlighted(id);
            if let Some((host, _)) = live_entry(id) {
                host.on_main(Box::new(move || apply_highlighted(id)));
            }
        } else {
            crate::platform::main_queue::on_main(move || apply_highlighted(id));
        }
    }

    pub(in crate::tray) fn rect(&self) -> Option<[i32; 4]> {
        let id = self.id;
        if let Some(mtm) = MainThreadMarker::new() {
            refresh_rect(id, mtm)
        } else {
            let cached = self.model.lock().unwrap_or_else(|e| e.into_inner()).rect;
            crate::platform::main_queue::on_main(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    let _ = refresh_rect(id, mtm);
                }
            });
            cached
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        let id = self.id;
        if MainThreadMarker::new().is_some() {
            remove_item(id);
        } else {
            crate::platform::main_queue::on_main(move || remove_item(id));
        }
    }
}
