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

use super::super::macos_state::{LiveMenuTarget, MacMenuPhase};
use super::super::{TrayError, primary_click_opens_menu};
use super::menu::{clear_menu_targets, make_image, update_open_menu};
use super::{ButtonTarget, Model, StatusItemHost, non_empty};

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
    if let Some((menu, _)) = detached {
        // SAFETY: clearing the menu's delegate on the main thread before dropping `target`.
        unsafe { menu.set_delegate(None) };
        clear_menu_targets(&menu);
    }
}

#[doc(hidden)] pub fn apply_menu(id: u64) {
    let Some((host, target, model)) = live_entry_with_target(id) else { return };
    let ivars = target.ivars();
    let phase = ivars.menu_phase.get();
    let live_target = phase.live_menu_target();
    let (should_attach, menu_gen, items_for_live) = {
        let mut m = model.lock().unwrap_or_else(|e| e.into_inner());
        m.menu_sync_queued = false;
        let attach = primary_click_opens_menu(m.menu_on_primary_click, !m.menu.is_empty());
        let need_items =
            live_target != LiveMenuTarget::None && ivars.applied_gen.get() != Some(m.menu_gen);
        let items = if need_items { Some(m.menu.clone()) } else { None };
        (attach, m.menu_gen, items)
    };
    if let Some(items) = items_for_live {
        let menu_target = match live_target {
            LiveMenuTarget::Attached => {
                ivars.attached_menu.borrow().as_ref().and_then(|(_, t)| t.clone())
            }
            LiveMenuTarget::Popup => ivars.last_menu.borrow().as_ref().map(|(_, t)| t.clone()),
            LiveMenuTarget::None => None,
        };
        if let Some(menu_target) = menu_target {
            update_open_menu(&menu_target, &items);
            ivars.applied_gen.set(Some(menu_gen));
        }
    }
    if should_attach {
        let mut slot = ivars.attached_menu.borrow_mut();
        if slot.is_none() {
            // SAFETY: `apply_menu` is only invoked on the macOS main thread.
            let menu = unsafe { NSMenu::new() };
            menu.set_autoenables_items(false);
            crate::native_menu::set_layout_direction(&menu);
            // SAFETY: `ButtonTarget` conforms to `NSMenuDelegate` (`menuNeedsUpdate:`,
            // `menuWillOpen:`, `menuDidClose:`) and stays retained in `ITEMS` until
            // `detach_attached_menu` clears it.
            unsafe { menu.set_delegate(Some(target.as_any_object())) };
            *slot = Some((menu.clone(), None));
            drop(slot);
            if phase != MacMenuPhase::TrackingPopup {
                host.set_menu(Some(&menu));
            }
        }
    } else if ivars.attached_menu.borrow().is_some() && !phase.defer_attached_detach() {
        host.set_menu(None);
        detach_attached_menu(&target);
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
    let mut phase = live.target.ivars().menu_phase.get();
    phase.reset();
    live.target.ivars().menu_phase.set(phase);
    live.model.lock().unwrap_or_else(|e| e.into_inner()).menu_open = false;
    detach_attached_menu(&live.target);
    let previous = live.target.ivars().last_menu.borrow_mut().take();
    if let Some((menu, _)) = previous {
        clear_menu_targets(&menu);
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
