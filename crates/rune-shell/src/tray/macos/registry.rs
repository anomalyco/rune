//! Live status items: the per-thread registry and the `apply_*` steps that sync a `Model` to its
//! `StatusItemHost`.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
};

use rune_core::fx::FxHashMap;
use rune_objc::Retained;
use rune_objc::app_kit::NSMenu;
use rune_objc::foundation::NSThread;

use super::super::{TrayError, primary_click_opens_menu};
use super::menu::{clear_menu_targets, make_image};
use super::native_handle::schedule_apply_menu;
use super::{
    ButtonTarget, LiveMenu, Model, ReconcileGuard, StatusItemHost, non_empty, reconcile_slot,
    sync_model_menu_open,
};

#[doc(hidden)] pub struct LiveItem {
    #[doc(hidden)] pub host: Rc<dyn StatusItemHost>,
    #[doc(hidden)] pub target: Retained<ButtonTarget>,
    #[doc(hidden)] pub model: Arc<Mutex<Model>>,
}

thread_local! {
    #[doc(hidden)] pub static ITEMS: RefCell<FxHashMap<u64, LiveItem>> =
        RefCell::new(FxHashMap::default());
}

#[doc(hidden)] pub fn live_entry(id: u64) -> Option<(Rc<dyn StatusItemHost>, Arc<Mutex<Model>>)> {
    ITEMS
        .try_with(|map| map.borrow().get(&id).map(|live| (live.host.clone(), live.model.clone())))
        .ok()
        .flatten()
}

fn live_entry_with_target(
    id: u64,
) -> Option<(Rc<dyn StatusItemHost>, Retained<ButtonTarget>, Arc<Mutex<Model>>)> {
    ITEMS
        .try_with(|map| {
            map.borrow()
                .get(&id)
                .map(|live| (live.host.clone(), live.target.clone(), live.model.clone()))
        })
        .ok()
        .flatten()
}

fn detach_attached_menu(target: &ButtonTarget) {
    let detached = target.ivars().attached_menu.borrow_mut().take();
    if let Some(live) = detached {
        // SAFETY: clearing the menu's delegate on the main thread before dropping `target`.
        unsafe { live.menu.set_delegate(None) };
        clear_menu_targets(&live.menu);
    }
}

#[doc(hidden)] pub fn apply_menu(id: u64) {
    let Some((_, entry_target, _)) = live_entry_with_target(id) else { return };
    let entry_ivars = entry_target.ivars();
    if entry_ivars.in_will_open.get() {
        entry_ivars.pending_reconcile.set(true);
        schedule_apply_menu(id);
        return;
    }
    let Some(_reconciling) = ReconcileGuard::enter(&entry_ivars.reconciling) else {
        entry_ivars.pending_reconcile.set(true);
        return;
    };
    loop {
        entry_ivars.pending_reconcile.set(false);
        let Some((host, target, model)) = live_entry_with_target(id) else { return };
        let ivars = target.ivars();
        let (should_attach, items) = {
            let m = model.lock().unwrap_or_else(|e| e.into_inner());
            let attach = primary_click_opens_menu(m.menu_on_primary_click, !m.menu.is_empty());
            let needs_items = ivars.popup_open.get()
                || (ivars.attached_open.get() && !ivars.refilling_attached.get());
            (attach, needs_items.then(|| m.menu.clone()))
        };
        if should_attach {
            let needs_create = ivars.attached_menu.borrow().is_none();
            if needs_create {
                // SAFETY: `apply_menu` is only invoked on the macOS main thread.
                let menu = unsafe { NSMenu::new() };
                menu.set_autoenables_items(false);
                crate::native_menu::set_layout_direction(&menu);
                // SAFETY: `ButtonTarget` conforms to `NSMenuDelegate` (`menuWillOpen:`,
                // `menuNeedsUpdate:`, `menuDidClose:`) and stays retained in `ITEMS` until
                // `detach_attached_menu` clears it.
                unsafe { menu.set_delegate(Some(target.as_any_object())) };
                let still_live = live_entry(id)
                    .is_some_and(|(_, live_model)| Arc::ptr_eq(&live_model, &model));
                let installed = if still_live {
                    let mut slot = ivars.attached_menu.borrow_mut();
                    if slot.is_none() {
                        *slot = Some(LiveMenu::empty(menu.clone()));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if installed {
                    host.set_menu(Some(&menu));
                } else {
                    // SAFETY: clearing the delegate on the unused main-thread `NSMenu` outside
                    // any `RefCell` borrow before dropping it.
                    unsafe { menu.set_delegate(None) };
                    clear_menu_targets(&menu);
                    drop(menu);
                    if !still_live {
                        return;
                    }
                }
            } else if ivars.attached_open.get()
                && !ivars.refilling_attached.get()
                && let Some(ref items) = items
            {
                let on_event = ivars.on_event.clone();
                reconcile_slot(&ivars.attached_menu, items, &on_event);
            }
        } else if ivars.attached_menu.borrow().is_some() {
            if ivars.attached_open.replace(false) {
                let open_menu = ivars.attached_menu.borrow().as_ref().map(|live| live.menu.clone());
                if let Some(menu) = open_menu {
                    clear_menu_targets(&menu);
                    menu.remove_all_items();
                }
                sync_model_menu_open(&model, ivars);
            }
            host.set_menu(None);
            detach_attached_menu(&target);
        }
        if ivars.popup_open.get()
            && !entry_ivars.pending_reconcile.get()
            && let Some(ref items) = items
        {
            let on_event = ivars.on_event.clone();
            reconcile_slot(&ivars.last_menu, items, &on_event);
        }
        if !entry_ivars.pending_reconcile.get() {
            break;
        }
    }
}

#[doc(hidden)] pub fn apply_accessibility(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    let (spec_id, label) = {
        let m = model.lock().unwrap_or_else(|e| e.into_inner());
        (m.id.clone(), m.accessibility_label.clone())
    };
    host.set_accessibility(non_empty(&spec_id), non_empty(&label));
}

#[doc(hidden)] pub fn apply_tooltip(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    let tip = model.lock().unwrap_or_else(|e| e.into_inner()).tooltip.clone();
    host.set_tooltip(non_empty(&tip));
}

#[doc(hidden)] pub fn apply_highlighted(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    let highlighted = model.lock().unwrap_or_else(|e| e.into_inner()).highlighted;
    host.set_highlighted(highlighted);
}

/// Image, title and click tracking can clear the button's highlight, so a highlight the app
/// still holds is set again after them.
#[doc(hidden)] pub fn reapply_highlight(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    if model.lock().unwrap_or_else(|e| e.into_inner()).highlighted {
        host.set_highlighted(true);
    }
}

#[doc(hidden)] pub fn apply_title(id: u64) {
    let Some((host, model)) = live_entry(id) else { return };
    let title = model.lock().unwrap_or_else(|e| e.into_inner()).title.clone();
    host.set_title(&title);
    reapply_highlight(id);
    model.lock().unwrap_or_else(|e| e.into_inner()).rect = host.screen_rect();
}

#[doc(hidden)] pub fn apply_icon(id: u64) -> Result<(), TrayError> {
    let Some((host, model)) = live_entry(id) else { return Ok(()) };
    let (icon, thickness, label) = {
        let m = model.lock().unwrap_or_else(|e| e.into_inner());
        (m.icon.clone(), m.thickness, m.accessibility_label.clone())
    };
    let image = make_image(&icon, thickness, &label)?;
    host.set_image(&image);
    reapply_highlight(id);
    model.lock().unwrap_or_else(|e| e.into_inner()).rect = host.screen_rect();
    Ok(())
}

#[doc(hidden)] pub fn refresh_rect(id: u64) -> Option<[i32; 4]> {
    let (host, model) = live_entry(id)?;
    let rect = host.screen_rect();
    model.lock().unwrap_or_else(|e| e.into_inner()).rect = rect;
    rect
}

#[doc(hidden)] pub fn remove_item(id: u64) {
    let Some(live) = ITEMS.try_with(|map| map.borrow_mut().remove(&id)).ok().flatten() else { return };
    let ivars = live.target.ivars();
    ivars.attached_open.set(false);
    ivars.popup_open.set(false);
    live.model.lock().unwrap_or_else(|e| e.into_inner()).menu_open = false;
    detach_attached_menu(&live.target);
    let previous = live.target.ivars().last_menu.borrow_mut().take();
    if let Some(prev) = previous {
        clear_menu_targets(&prev.menu);
    }
    live.host.remove();
}

#[doc(hidden)] pub fn remove_all_on_main() {
    let ids: Vec<u64> =
        ITEMS.try_with(|map| map.borrow().keys().copied().collect()).unwrap_or_default();
    for id in ids {
        remove_item(id);
    }
}

#[doc(hidden)] pub fn remove_all() {
    if NSThread::is_main_thread() {
        remove_all_on_main();
    } else {
        crate::platform::main_queue::on_main(remove_all_on_main);
    }
}
