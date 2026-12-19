//! `Native`: the tray's handle to its live status item; every setter hops to the main queue.

use std::rc::Rc;
use std::sync::{Arc, Mutex, atomic::Ordering};

use rune_objc::app_kit::NSStatusBar;
use rune_objc::foundation::NSThread;
use rune_objc::msg_send;

use super::super::macos_state::{MenuSyncPlan, plan_menu_sync};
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

#[doc(hidden)] pub struct Native {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub model: Arc<Mutex<Model>>,
}

impl Native {
    #[doc(hidden)] pub fn new(spec: TraySpec, on_event: Handler) -> Result<Self, TrayError> {
        if !NSThread::is_main_thread() {
            return Err(TrayError::Backend("macOS tray must be created on the main thread".into()));
        }
        // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
        let bar = unsafe { NSStatusBar::system_status_bar() };
        // SAFETY: `bar` is the live `NSStatusBar` singleton; `-thickness` returns `CGFloat` (`f64`).
        let raw_thickness: f64 = unsafe { msg_send![&bar, thickness] };
        let thickness = valid_thickness(raw_thickness);
        let label = accessibility_label(&spec).to_owned();
        let image = make_image(&spec.icon, thickness, &label)?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let model = Arc::new(Mutex::new(Model::from_spec(spec, thickness, label)));
        let target = alloc_button_target(id, model.clone(), on_event);
        let host = Rc::new(SystemStatusItem::new(bar, &target)?);
        Ok(install_native(id, model, target, host, &image))
    }

    #[doc(hidden)] pub fn set_menu(&self, menu: Vec<TrayItem>) {
        let is_main = NSThread::is_main_thread();
        let plan = {
            let mut m = self.model.lock().unwrap_or_else(|e| e.into_inner());
            m.menu = menu;
            m.menu_gen = m.menu_gen.wrapping_add(1);
            plan_menu_sync(
                m.menu_on_primary_click,
                m.menu_open,
                is_main,
                &mut m.menu_sync_queued,
            )
        };
        let id = self.id;
        match plan {
            MenuSyncPlan::None => {}
            MenuSyncPlan::RunNow => apply_menu(id),
            MenuSyncPlan::PostToMain => {
                crate::platform::main_queue::on_main(move || {
                    if NSThread::is_main_thread() {
                        apply_menu(id);
                    }
                });
            }
        }
    }

    #[doc(hidden)] pub fn set_tooltip(&self, tooltip: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).tooltip = tooltip;
        let id = self.id;
        if NSThread::is_main_thread() {
            apply_tooltip(id);
        } else {
            crate::platform::main_queue::on_main(move || apply_tooltip(id));
        }
    }

    #[doc(hidden)] pub fn set_accessibility_label(&self, label: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).accessibility_label = label;
        let id = self.id;
        if NSThread::is_main_thread() {
            apply_accessibility(id);
        } else {
            crate::platform::main_queue::on_main(move || apply_accessibility(id));
        }
    }

    #[doc(hidden)] pub fn set_icon(&self, icon: TrayIcon) -> Result<(), TrayError> {
        let thickness = self.model.lock().unwrap_or_else(|e| e.into_inner()).thickness;
        validate_icon_layout(&icon, thickness)?;
        self.model.lock().unwrap_or_else(|e| e.into_inner()).icon = icon;
        let id = self.id;
        if NSThread::is_main_thread() {
            apply_icon(id)
        } else {
            crate::platform::main_queue::on_main(move || {
                if NSThread::is_main_thread() {
                    apply_icon(id).ok();
                }
            });
            Ok(())
        }
    }

    #[doc(hidden)] pub fn set_icon_name(&self, _name: String) {}

    #[doc(hidden)] pub fn set_title(&self, title: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).title = title;
        let id = self.id;
        if NSThread::is_main_thread() {
            apply_title(id);
        } else {
            crate::platform::main_queue::on_main(move || {
                if NSThread::is_main_thread() {
                    apply_title(id);
                }
            });
        }
    }

    #[doc(hidden)] pub fn set_highlighted(&self, highlighted: bool) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).highlighted = highlighted;
        let id = self.id;
        // From a tray callback this runs inside the button's click tracking, which unhighlights
        // the button when it ends; applying the model's latest value on the next main-queue turn
        // lands after that.
        if NSThread::is_main_thread() {
            apply_highlighted(id);
            if let Some((host, _)) = live_entry(id) {
                host.on_main(Box::new(move || apply_highlighted(id)));
            }
        } else {
            crate::platform::main_queue::on_main(move || apply_highlighted(id));
        }
    }

    #[doc(hidden)] pub fn rect(&self) -> Option<[i32; 4]> {
        let id = self.id;
        if NSThread::is_main_thread() {
            refresh_rect(id)
        } else {
            let cached = self.model.lock().unwrap_or_else(|e| e.into_inner()).rect;
            crate::platform::main_queue::on_main(move || {
                if NSThread::is_main_thread() {
                    let _ = refresh_rect(id);
                }
            });
            cached
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        let id = self.id;
        if NSThread::is_main_thread() {
            remove_item(id);
        } else {
            crate::platform::main_queue::on_main(move || remove_item(id));
        }
    }
}
