//! Main-thread AppKit adapter. Adds one optional selector to winit's existing delegate;
//! never replaces the delegate or any existing method. The hook returns nil after teardown.

#![allow(unsafe_code)]

use super::{Description, EntryKind, Location, MenuError};
use std::{cell::{Cell, RefCell}, ffi::{c_char, c_void}, sync::Arc};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel, rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, Sel}};
use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
use objc2_foundation::{NSObject, NSString};

type Sink = Arc<dyn Fn(&str) + Send + Sync>;
struct Action { id: String, enabled: bool, keys_first: bool, sink: Sink }
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneNativeMenuTarget"]
    #[ivars = Action]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(runeMenuAction:))]
        fn perform(&self, _sender: &NSMenuItem) {
            let Action { id, enabled, keys_first, sink } = self.ivars();
            if *enabled && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (id, sink) = (id.clone(), sink.clone());
                let run: Arc<dyn Fn() + Send + Sync> = Arc::new(move || sink(&id));
                if !*keys_first || !super::standard_macos::defer_key(run.clone()) { run(); }
            })).is_err() { eprintln!("rune: native menu callback panicked"); }
        }
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, _sender: &NSMenuItem) -> bool { self.ivars().enabled }
    }
);

thread_local! {
    static OWNED: Cell<bool> = const { Cell::new(false) };
    static DOCK: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    /// The jump list's Dock menu (`set_jump_list`), shown when the app's menus put nothing there.
    #[allow(clippy::type_complexity)]
    static JUMP: RefCell<Option<(Retained<NSMenu>, Vec<Retained<MenuTarget>>)>> = const { RefCell::new(None) };
    static HOOKED: Cell<*const AnyClass> = const { Cell::new(std::ptr::null()) };
}
unsafe extern "C" {
    fn class_addMethod(class: *const AnyClass, selector: Sel, implementation: *const c_void, types: *const c_char) -> Bool;
}
/// `-applicationDockMenu:`. The menu goes back autoreleased, so replacing `DOCK` or `JUMP` while
/// AppKit still reads it can't free it; a panic or a thread already tearing down answers nil.
extern "C" fn dock_menu(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> *mut AnyObject {
    std::panic::catch_unwind(|| {
        let dock = DOCK.try_with(|slot| slot.try_borrow().ok().and_then(|s| s.clone())).ok().flatten();
        let menu = dock.or_else(|| {
            JUMP.try_with(|slot| slot.try_borrow().ok().and_then(|s| s.as_ref().map(|(m, _)| m.clone()))).ok().flatten()
        });
        menu.map_or(std::ptr::null_mut(), |m| Retained::autorelease_return(m).cast::<AnyObject>())
    })
    .unwrap_or(std::ptr::null_mut())
}

/// The jump list as the Dock menu: its tasks, then each category under a disabled title. A pick
/// arrives as a link the app opens (`App::on_open_url`), as a Windows jump list entry does.
pub(crate) fn set_jump_menu(list: &crate::jump_list::JumpList) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    if install_dock_hook(&app).is_err() { return; }
    install_jump_menu(mtm, list);
}

/// Builds the jump list's Dock menu and puts it in `JUMP`, detaching the menu it replaces.
pub(super) fn install_jump_menu(mtm: MainThreadMarker, list: &crate::jump_list::JumpList) {
    let sink: Sink = Arc::new(|argument: &str| crate::open_url::incoming::receive(argument.to_owned()));
    let menu = NSMenu::new(mtm);
    let mut targets = Vec::new();
    // SAFETY: AppKit calls on the main thread; each item's target is kept in JUMP for as long as
    // the menu holds the item.
    unsafe {
        let mut add = |title: &str, argument: Option<&str>| {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &NSString::from_str(title), argument.map(|_| sel!(runeMenuAction:)), &NSString::from_str(""));
            if let Some(argument) = argument {
                let target: Retained<MenuTarget> = msg_send![super(mtm.alloc().set_ivars(Action { id: argument.to_owned(), enabled: true, keys_first: false, sink: sink.clone() })), init];
                item.setTarget(Some(&target));
                targets.push(target);
            } else {
                item.setEnabled(false);
            }
            menu.addItem(&item);
        };
        for task in &list.tasks { add(&task.title, Some(&task.argument)); }
        for (name, items) in &list.categories {
            if menu.numberOfItems() > 0 { menu.addItem(&NSMenuItem::separatorItem(mtm)); }
            add(name, None);
            for item in items { add(&item.title, Some(&item.argument)); }
        }
    }
    let previous = JUMP.with(|slot| slot.borrow_mut().replace((menu, targets)));
    // AppKit's item targets don't retain them, and the Dock may still hold the old menu: detach
    // its items before its targets go, as `Native::clear` does.
    if let Some((old, _targets)) = previous {
        for i in 0..old.numberOfItems() {
            if let Some(item) = old.itemAtIndex(i) {
                // SAFETY: main-thread AppKit item of a menu this module built.
                unsafe { clear_item_targets(&item) };
            }
        }
    }
}
/// What `-applicationDockMenu:` answers now, retained past the pool it was autoreleased into.
#[cfg(test)]
pub(super) fn answered_dock_menu() -> Option<Retained<NSMenu>> {
    objc2::rc::autoreleasepool(|_| {
        let raw = dock_menu(std::ptr::null_mut(), sel!(applicationDockMenu:), std::ptr::null_mut());
        // SAFETY: `dock_menu` returns nil or an autoreleased `NSMenu`, live in this pool.
        unsafe { Retained::retain(raw.cast::<NSMenu>()) }
    })
}
fn install_dock_hook(app: &NSApplication) -> Result<(), MenuError> {
    // SAFETY: AppKit calls and Objective-C runtime mutation occur only on the main thread.
    // The added selector has the exact NSObject*, SEL, NSApplication* -> NSMenu* ABI.
    unsafe {
        let delegate: *mut AnyObject = msg_send![app, delegate];
        let delegate = delegate.as_ref().ok_or_else(|| MenuError::Backend("missing application delegate".into()))?;
        let class = delegate.class();
        if HOOKED.with(|slot| std::ptr::eq(slot.get(), class)) { return Ok(()); }
        let selector = sel!(applicationDockMenu:);
        let exists: bool = msg_send![delegate, respondsToSelector: selector];
        if exists { return Err(MenuError::Backend("application delegate already supplies a Dock menu".into())); }
        if !class_addMethod(class, selector, dock_menu as *const c_void, c"@@:@".as_ptr()).as_bool() {
            return Err(MenuError::Backend("could not install Dock menu hook".into()));
        }
        HOOKED.with(|slot| slot.set(class));
        // Refresh AppKit's optional-selector cache, retaining the exact winit delegate.
        let _: () = msg_send![app, setDelegate: delegate];
    }
    Ok(())
}

pub(super) struct Native {
    mtm: MainThreadMarker,
    entries: Vec<(Retained<NSMenu>, Retained<NSMenuItem>)>,
    /// Top-level menus it made, in their menu bars.
    tops: Vec<(Retained<NSMenu>, Retained<NSMenuItem>)>,
    targets: Vec<Retained<MenuTarget>>,
    repeats: Option<super::repeat_macos::Monitor>,
}
impl Native {
    pub(super) fn new() -> Result<Self, MenuError> {
        let mtm = MainThreadMarker::new().ok_or_else(|| MenuError::Backend("menus require the main thread".into()))?;
        if OWNED.with(|owned| owned.replace(true)) { return Err(MenuError::InUse); }
        Ok(Self { mtm, entries: Vec::new(), tops: Vec::new(), targets: Vec::new(), repeats: None })
    }
    fn clear(&mut self) {
        self.repeats = None;
        for (menu, item) in self.entries.drain(..) {
            // SAFETY: AppKit's target is non-retaining. Clear targets recursively through any
            // nested submenus before releasing our targets, even if a currently tracking menu
            // keeps removed items alive.
            unsafe { clear_item_targets(&item); menu.removeItem(&item); }
        }
        // A menu the standard items joined stays for them.
        for (root, top) in self.tops.drain(..) { super::default_macos::remove_top_if_empty(&root, &top); }
        self.targets.clear();
        DOCK.with(|slot| *slot.borrow_mut() = None);
        super::default_macos::sync_standard(&NSApplication::sharedApplication(self.mtm));
    }
    pub(super) fn set(&mut self, descriptions: &[Description], sink: Sink) -> Result<(), MenuError> {
        // SAFETY: self carries a main-thread marker. All menus/items are owned here or
        // retained from AppKit, indices are bounded, and targets outlive their items.
        unsafe {
        let app = NSApplication::sharedApplication(self.mtm);
        if descriptions.iter().any(|d| d.meta.location == Location::Dock) { install_dock_hook(&app)?; }
        // Construct all items, nested submenus, and targets before removing the previous snapshot.
        let mut new_targets = Vec::new();
        let prepared: Vec<_> = descriptions.iter().map(|d| {
            let item = build_item(self.mtm, d, true, &sink, &mut new_targets);
            (d, item)
        }).collect();
        self.clear();
        // Ensure the default menu bar exists before `adding` releases yieldable keys (including
        // built-in Quit's ⌘Q), so a custom item claiming ⌘Q never collides with `terminate:`.
        if descriptions.iter().any(|d| d.meta.location != Location::Dock) {
            let _ = super::ensure_default_menu(&app);
        }
        let mut repeated = Vec::new();
        super::default_macos::adding(&app, || {
            let mut last_app_item: Option<Retained<NSMenuItem>> = None;
            let mut custom_about = false;
            // Items placed so far by id, and the last one placed after each anchor.
            let mut placed: Vec<(&str, Retained<NSMenuItem>)> = Vec::new();
            let mut chained: Vec<(&str, Retained<NSMenuItem>)> = Vec::new();
            for (d, item) in prepared {
                if d.meta.replaces_about { item.setTag(super::default_macos::ABOUT_REPLACEMENT); }
                let location = &d.meta.location;
                let menu = if *location == Location::Dock {
                    DOCK.with(|slot| slot.borrow_mut().get_or_insert_with(|| NSMenu::new(self.mtm)).clone())
                } else {
                    let root = super::ensure_default_menu(&app);
                    // An app-supplied empty root is preserved. Reserve its first slot for
                    // the app menu even when a named-menu item appears first in the snapshot.
                    if root.numberOfItems() == 0 { self.add_top(&root, "Application"); }
                    match location {
                        Location::App => {
                            if let Some(first) = (root.numberOfItems() > 0).then(|| root.itemAtIndex(0)).flatten().and_then(|i| i.submenu()) { first }
                            else { self.add_top(&root, "Application") }
                        }
                        Location::Named(name) => {
                            let existing = (0..root.numberOfItems()).filter_map(|i| root.itemAtIndex(i))
                                .find(|i| super::default_macos::name(i) == *name).and_then(|i| i.submenu());
                            existing.unwrap_or_else(|| self.add_top(&root, name))
                        }
                        Location::Dock => unreachable!(),
                    }
                };
                if d.meta.replaces_about {
                    menu.insertItem_atIndex(&item, 0);
                    custom_about = true;
                } else if insert_after_anchor(&menu, d.meta.after.as_deref(), &item, &placed, &mut chained) {
                    // Inserted after its anchor; the helper kept the chain in order.
                } else if *location == Location::App {
                    // App items follow the app menu's About item (custom or standard), where
                    // AppKit apps list Check for Updates… and Settings…; an app menu without
                    // one takes them first.
                    let index = last_app_item.as_ref()
                        .map(|prev| menu.indexOfItem(prev))
                        .filter(|&i| i >= 0)
                        .map(|i| i + 1)
                        .unwrap_or_else(|| {
                            let first = (menu.numberOfItems() > 0).then(|| menu.itemAtIndex(0)).flatten();
                            let about = custom_about || first.and_then(|i| i.action()) == Some(sel!(orderFrontStandardAboutPanel:));
                            isize::from(about)
                        });
                    menu.insertItem_atIndex(&item, index);
                    last_app_item = Some(item.clone());
                } else {
                    menu.addItem(&item);
                }
                if !matches!(d.kind, EntryKind::Separator) { placed.push((&d.meta.id, item.clone())); }
                if *location != Location::Dock { collect_repeats(&item, &mut repeated); }
                self.entries.push((menu, item));
            }
        });
        self.targets = new_targets;
        self.repeats = super::repeat_macos::Monitor::new(repeated);
        // Each menu reads the app's way; the bar keeps the system's order of its menus.
        if let Some(root) = app.mainMenu() {
            for top in (0..root.numberOfItems()).filter_map(|i| root.itemAtIndex(i)).filter_map(|i| i.submenu()) {
                super::set_layout_direction(&top);
            }
        }
        DOCK.with(|slot| {
            if let Some(dock) = slot.borrow().as_ref() {
                super::set_layout_direction(dock);
            }
        });
        Ok(())
        }
    }
    fn add_top(&mut self, root: &Retained<NSMenu>, name: &str) -> Retained<NSMenu> {
        let (top, menu) = super::default_macos::add_top(self.mtm, root, name);
        self.tops.push((root.clone(), top));
        menu
    }
}

/// Builds one `NSMenuItem` (leaf action, separator, or recursive submenu), appending every
/// created `MenuTarget` to `targets`. `ancestors_enabled` is false whenever an enclosing submenu
/// is disabled, so nested targets refuse to validate or fire even via key equivalents.
unsafe fn build_item(
    mtm: MainThreadMarker,
    d: &Description,
    ancestors_enabled: bool,
    sink: &Sink,
    targets: &mut Vec<Retained<MenuTarget>>,
) -> Retained<NSMenuItem> {
    // SAFETY: caller holds a main-thread marker; every MenuTarget is pushed into `targets`
    // and kept alive until `clear_item_targets` detaches it.
    unsafe {
        match &d.kind {
            EntryKind::Separator => NSMenuItem::separatorItem(mtm),
            EntryKind::Action => {
                let effective_enabled = ancestors_enabled && d.meta.enabled;
                let target: Retained<MenuTarget> = msg_send![super(mtm.alloc().set_ivars(Action {
                    id: d.meta.id.clone(),
                    enabled: effective_enabled,
                    keys_first: d.meta.keys_first,
                    sink: sink.clone(),
                })), init];
                let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(&d.meta.title),
                    Some(sel!(runeMenuAction:)),
                    &NSString::from_str(""),
                );
                item.setTarget(Some(&target));
                item.setEnabled(effective_enabled);
                item.setState(if d.meta.checked { 1 } else { 0 });
                item.setAlternate(d.meta.alternate);
                super::set_key_equivalent(&item, d.meta.equivalent.as_ref());
                targets.push(target);
                item
            }
            EntryKind::Submenu(children) => {
                let effective_enabled = ancestors_enabled && d.meta.enabled;
                let title = NSString::from_str(&d.meta.title);
                let submenu = NSMenu::new(mtm);
                submenu.setTitle(&title);
                submenu.setAutoenablesItems(false);
                let mut placed: Vec<(&str, Retained<NSMenuItem>)> = Vec::new();
                let mut chained: Vec<(&str, Retained<NSMenuItem>)> = Vec::new();
                for child in children {
                    let ns_child = build_item(mtm, child, effective_enabled, sink, targets);
                    if !insert_after_anchor(&submenu, child.meta.after.as_deref(), &ns_child, &placed, &mut chained) {
                        submenu.addItem(&ns_child);
                    }
                    if !matches!(child.kind, EntryKind::Separator) {
                        placed.push((&child.meta.id, ns_child));
                    }
                }
                let item = NSMenuItem::new(mtm);
                item.setTitle(&title);
                item.setSubmenu(Some(&submenu));
                item.setEnabled(effective_enabled);
                item.setState(if d.meta.checked { 1 } else { 0 });
                item.setAlternate(d.meta.alternate);
                item
            }
        }
    }
}

/// Detaches targets and actions recursively through any nested submenus before releasing
/// `Native::targets`. Shared with `popup_menu::macos`.
pub(crate) unsafe fn clear_item_targets(item: &NSMenuItem) {
    // SAFETY: main-thread AppKit items; indices are bounded by `numberOfItems`.
    unsafe {
        if let Some(submenu) = item.submenu() {
            for i in 0..submenu.numberOfItems() {
                if let Some(child) = submenu.itemAtIndex(i) {
                    clear_item_targets(&child);
                }
            }
        }
        item.setTarget(None);
        item.setAction(None);
    }
}

/// Inserts `item` directly after its `after` anchor when this menu already holds that anchor,
/// remembering it as the last item placed after that anchor so a chain keeps the order given.
fn insert_after_anchor<'a>(
    menu: &NSMenu,
    after: Option<&'a str>,
    item: &Retained<NSMenuItem>,
    placed: &[(&'a str, Retained<NSMenuItem>)],
    chained: &mut Vec<(&'a str, Retained<NSMenuItem>)>,
) -> bool {
    let Some((anchor, index)) = after.and_then(|anchor| anchor_index(menu, anchor, placed, &chained[..]).map(|index| (anchor, index))) else {
        return false;
    };
    menu.insertItem_atIndex(item, index + 1);
    chained.retain(|(c, _)| *c != anchor);
    chained.push((anchor, item.clone()));
    true
}

/// Where `MenuItem::after`'s `anchor` is in `menu`: the last item already placed after it, else
/// this app's item with that id, else a native item with that AppKit action.
fn anchor_index(menu: &NSMenu, anchor: &str, placed: &[(&str, Retained<NSMenuItem>)], chained: &[(&str, Retained<NSMenuItem>)]) -> Option<isize> {
    let index_of = |item: &NSMenuItem| Some(menu.indexOfItem(item)).filter(|&i| i >= 0);
    let find = |list: &[(&str, Retained<NSMenuItem>)]| list.iter().filter(|(a, _)| *a == anchor).find_map(|(_, item)| index_of(item));
    find(chained).or_else(|| find(placed)).or_else(|| {
        (0..menu.numberOfItems()).find(|&i| menu.itemAtIndex(i).and_then(|item| item.action()).is_some_and(|a| a.name().to_str() == Ok(anchor)))
    })
}
impl Drop for Native {
    fn drop(&mut self) {
        self.clear();
        OWNED.with(|owned| owned.set(false));
    }
}

fn collect_repeats(item: &Retained<NSMenuItem>, out: &mut Vec<super::repeat_macos::Item>) {
    if !super::repeat_macos::available(item) { return; }
    if let Some(menu) = item.submenu() {
        for i in 0..menu.numberOfItems() {
            if let Some(child) = menu.itemAtIndex(i) { collect_repeats(&child, out); }
        }
    } else if let Some(target) = item.target().and_then(|target| target.downcast::<MenuTarget>().ok()) {
        let Action { id, enabled, keys_first, sink } = target.ivars();
        if *enabled && *keys_first {
            let (id, sink) = (id.clone(), sink.clone());
            out.push((item.clone(), Arc::new(move || sink(&id))));
        }
    }
}
