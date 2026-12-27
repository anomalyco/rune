//! Main-thread AppKit adapter. Registers its Dock menu provider directly on
//! `RuneApplicationDelegate::applicationDockMenu:` without runtime `class_addMethod`.

#![allow(unsafe_code)]

use std::{
    cell::{Cell, RefCell, UnsafeCell},
    ffi::{CStr, c_void},
    marker::{PhantomData, PhantomPinned},
    mem, ptr,
    sync::{Arc, OnceLock},
};

use super::{Description, EntryKind, Location, MenuError};
use rune_objc::app_kit::{NSApplication, NSMenu, NSMenuItem};
use rune_objc::foundation::NSThread;
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NO, NSInteger, NSString, ObjcObject, RefType, Retained, Sel,
    class, from_objc_bool, ivar_ptr_mut, msg_send, msg_send_super, objc_bool, register_once, sel,
};

#[doc(hidden)] pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;
struct Action {
    id: String,
    enabled: bool,
    keys_first: bool,
    sink: Sink,
}

#[cfg(target_arch = "aarch64")]
const BOOL_METHOD_1: &CStr = c"B@:@";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_METHOD_1: &CStr = c"c@:@";

#[repr(C)]
struct MenuTarget {
    _priv: [u8; 0],
    _opaque: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
}

// SAFETY: `MenuTarget` is a `#[repr(C)]` align-1 zero-sized opaque Objective-C wrapper.
unsafe impl RefType for MenuTarget {}
// SAFETY: `MenuTarget` represents a live instance of `RuneNativeMenuTarget`.
unsafe impl ObjcObject for MenuTarget {}

impl MenuTarget {
    fn class() -> &'static Class {
        static CLS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLS, class!(NSObject), c"RuneNativeMenuTarget", |builder| {
            // SAFETY: `_state` holds a `Box<Action>` raw pointer (`^v`), zero-initialized by `alloc`
            // and reclaimed once in `dealloc`.
            assert!(unsafe { builder.add_ivar::<*mut c_void>(c"_state", c"^v") });
            // SAFETY: function pointer signatures match their Objective-C selector encodings.
            unsafe {
                let perform = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(menu_target_perform);
                let validate = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> BOOL,
                    Imp,
                >(menu_target_validate);
                let dealloc = mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    menu_target_dealloc,
                );
                assert!(builder.add_method(sel!(runeMenuAction:), perform, c"v@:@"));
                assert!(builder.add_method(sel!(validateMenuItem:), validate, BOOL_METHOD_1));
                assert!(builder.add_method(sel!(dealloc), dealloc, c"v@:"));
            }
        })
    }

    fn new(action: Action) -> Retained<Self> {
        let cls = Self::class();
        // SAFETY: `cls` is a registered `NSObject` subclass; `alloc`/`init` returns `+1` or null.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        let target: Retained<Self> = unsafe { Retained::from_retained(raw.cast::<Self>()) }
            .expect("RuneNativeMenuTarget alloc/init returned NULL");
        let boxed = Box::into_raw(Box::new(action)).cast::<c_void>();
        // SAFETY: `_state` is a registered `*mut c_void` ivar, initially null; `dealloc` frees it once.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(target.as_ptr().cast::<AnyObject>(), c"_state")
                .expect("missing _state ivar");
            ptr::write(slot, boxed);
        }
        target
    }

    fn ivars(&self) -> &Action {
        // SAFETY: `_state` is written once in `new` before `self` is exposed and remains immutable
        // until `dealloc` runs after the final release.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(ptr::from_ref(self).cast_mut().cast(), c"_state")
                .expect("missing _state ivar");
            let raw = ptr::read(slot);
            assert!(!raw.is_null(), "RuneNativeMenuTarget _state was null");
            &*raw.cast::<Action>()
        }
    }

    fn as_any_object(&self) -> &AnyObject {
        // SAFETY: `Self` and `AnyObject` are both align-1 zero-sized opaque Objective-C wrappers.
        unsafe { &*ptr::from_ref(self).cast::<AnyObject>() }
    }
}

unsafe extern "C-unwind" fn menu_target_perform(
    this: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) {
    if this.is_null() {
        return;
    }
    // SAFETY: AppKit invokes `runeMenuAction:` on a live `RuneNativeMenuTarget` on the main thread.
    let target = unsafe { &*this.cast::<MenuTarget>() };
    let Action { id, enabled, keys_first, sink } = target.ivars();
    if *enabled
        && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (id, sink) = (id.clone(), sink.clone());
            let run: Arc<dyn Fn() + Send + Sync> = Arc::new(move || sink(&id));
            let defer = *keys_first || rune_el::hooks::focus_claims_menu_keys();
            if !defer || !super::standard_macos::defer_key(run.clone()) {
                run();
            }
        }))
        .is_err()
    {
        eprintln!("rune: native menu callback panicked");
    }
}

unsafe extern "C-unwind" fn menu_target_validate(
    this: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) -> BOOL {
    if this.is_null() {
        return NO;
    }
    // SAFETY: AppKit invokes `validateMenuItem:` on a live `RuneNativeMenuTarget` on the main thread.
    let target = unsafe { &*this.cast::<MenuTarget>() };
    objc_bool(target.ivars().enabled)
}

unsafe extern "C-unwind" fn menu_target_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `dealloc` runs once on a `RuneNativeMenuTarget` whose retain count reached zero;
    // null the ivar before dropping `Action`, then forward to `-[NSObject dealloc]`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, c"_state") {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<Action>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

fn item_action(item: &NSMenuItem) -> Option<Sel> {
    // SAFETY: `item` is a live `NSMenuItem`; `-action` returns a nullable `SEL`.
    unsafe { msg_send![item, action] }
}

fn item_target(item: &NSMenuItem) -> Option<Retained<AnyObject>> {
    // SAFETY: `item` is a live `NSMenuItem`; `-target` returns a nullable `+0` `id`.
    let raw: *mut AnyObject = unsafe { msg_send![item, target] };
    // SAFETY: `raw` is null or a valid Objective-C object.
    unsafe { Retained::retain_raw(raw) }
}

fn menu_index_of_item(menu: &NSMenu, item: &NSMenuItem) -> NSInteger {
    // SAFETY: `menu` and `item` are live AppKit objects on the main thread.
    unsafe { msg_send![menu, indexOfItem: item.as_ptr()] }
}

thread_local! {
    static OWNED: Cell<bool> = const { Cell::new(false) };
    static DOCK: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    /// The jump list's Dock menu (`set_jump_list`), shown when the app's menus put nothing there.
    static JUMP: RefCell<Option<(Retained<NSMenu>, Vec<Retained<MenuTarget>>)>> = const { RefCell::new(None) };
}

fn current_dock_menu() -> Option<Retained<NSMenu>> {
    let dock = DOCK.try_with(|slot| slot.try_borrow().ok().and_then(|s| s.clone())).ok().flatten();
    dock.or_else(|| {
        JUMP.try_with(|slot| {
            slot.try_borrow().ok().and_then(|s| s.as_ref().map(|(m, _)| m.clone()))
        })
        .ok()
        .flatten()
    })
}

/// The jump list as the Dock menu: its tasks, then each category under a disabled title. A pick
/// arrives as a link the app opens (`App::on_open_url`), as a Windows jump list entry does.
#[doc(hidden)] pub fn set_jump_menu(list: &crate::jump_list::JumpList) {
    rune_host::app::ensure_host_hooks();
    if !NSThread::is_main_thread() {
        return;
    }
    if install_dock_hook().is_err() {
        return;
    }
    install_jump_menu(list);
}

/// Builds the jump list's Dock menu and puts it in `JUMP`, detaching the menu it replaces.
#[doc(hidden)] pub fn install_jump_menu(list: &crate::jump_list::JumpList) {
    let sink: Sink =
        Arc::new(|argument: &str| crate::open_url::incoming::receive(argument.to_owned()));
    // SAFETY: caller guarantees main-thread execution.
    let menu = unsafe { NSMenu::new() };
    let mut targets = Vec::new();
    let mut add = |title: &str, argument: Option<&str>| {
        // SAFETY: main-thread `NSMenuItem` construction; `target` is kept in `JUMP` for as long
        // as the menu holds the item.
        let item = unsafe {
            NSMenuItem::with_title_action_key_equivalent(
                &NSString::from_str(title),
                argument.map(|_| sel!(runeMenuAction:)),
                &NSString::from_str(""),
            )
        };
        if let Some(argument) = argument {
            let target = MenuTarget::new(Action {
                id: argument.to_owned(),
                enabled: true,
                keys_first: false,
                sink: sink.clone(),
            });
            // SAFETY: `target` implements `runeMenuAction:` and outlives the item's binding.
            unsafe { item.set_target(Some(target.as_any_object())) };
            targets.push(target);
        } else {
            item.set_enabled(false);
        }
        menu.add_item(&item);
    };
    for task in &list.tasks {
        add(&task.title, Some(&task.argument));
    }
    for (name, items) in &list.categories {
        if menu.number_of_items() > 0 {
            // SAFETY: caller guarantees main-thread execution.
            let sep = unsafe { NSMenuItem::separator_item() };
            menu.add_item(&sep);
        }
        add(name, None);
        for item in items {
            add(&item.title, Some(&item.argument));
        }
    }
    let previous = JUMP.with(|slot| slot.borrow_mut().replace((menu, targets)));
    // AppKit's item targets don't retain them, and the Dock may still hold the old menu: detach
    // its items before its targets go, as `Native::clear` does.
    if let Some((old, _targets)) = previous {
        for i in 0..old.number_of_items() {
            if let Some(item) = old.item_at_index(i) {
                // SAFETY: main-thread AppKit item of a menu this module built.
                unsafe { clear_item_targets(&item) };
            }
        }
    }
}

/// What `-applicationDockMenu:` answers now.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn answered_dock_menu() -> Option<Retained<NSMenu>> {
    current_dock_menu()
}

fn install_dock_hook() -> Result<(), MenuError> {
    winit::platform::macos::set_dock_menu_provider(Some(Box::new(current_dock_menu)))
        .map_err(|msg| MenuError::Backend(msg.into()))
}

struct Entry {
    menu: Retained<NSMenu>,
    item: Retained<NSMenuItem>,
    /// Placed in the menu's default trailing position (not `replaces_about`, `after`, or `Location::App`).
    appended: bool,
}

#[doc(hidden)] pub struct Native {
    entries: Vec<Entry>,
    /// Top-level menus it made, in their menu bars.
    tops: Vec<(Retained<NSMenu>, Retained<NSMenuItem>)>,
    targets: Vec<Retained<MenuTarget>>,
    repeats: Option<super::repeat_macos::Monitor>,
}

impl Native {
    #[doc(hidden)] pub fn new() -> Result<Self, MenuError> {
        if !NSThread::is_main_thread() {
            return Err(MenuError::Backend("menus require the main thread".into()));
        }
        if OWNED.with(|owned| owned.replace(true)) {
            return Err(MenuError::InUse);
        }
        Ok(Self { entries: Vec::new(), tops: Vec::new(), targets: Vec::new(), repeats: None })
    }

    /// Before `clear` removes this app's items, remembers for each menu the first non-app item
    /// after the last default-placed app item so `set` can re-insert ahead of AppKit-injected
    /// trailing items (such as **Enter Full Screen** in **View**).
    fn trailing_anchors(&self) -> Vec<(Retained<NSMenu>, Retained<NSMenuItem>)> {
        let mut menus: Vec<&Retained<NSMenu>> = Vec::new();
        for entry in &self.entries {
            if entry.appended && !menus.iter().any(|m| ptr::eq(m.as_ptr(), entry.menu.as_ptr())) {
                menus.push(&entry.menu);
            }
        }
        let mut anchors = Vec::new();
        let mut slots = Vec::new();
        for menu in menus {
            let count = menu.number_of_items();
            let cap = usize::try_from(count).unwrap_or(0);
            slots.clear();
            slots.reserve(cap);
            let mut items = Vec::with_capacity(cap);
            for i in 0..count {
                let Some(item) = menu.item_at_index(i) else { continue };
                let slot = self
                    .entries
                    .iter()
                    .find(|e| {
                        ptr::eq(e.menu.as_ptr(), menu.as_ptr())
                            && ptr::eq(e.item.as_ptr(), item.as_ptr())
                    })
                    .map_or(super::standard::MenuSlot::Foreign, |e| {
                        if e.appended {
                            super::standard::MenuSlot::Appended
                        } else {
                            super::standard::MenuSlot::Anchored
                        }
                    });
                slots.push(slot);
                items.push(item);
            }
            if let Some(index) = super::standard::trailing_anchor_index(&slots) {
                anchors.push((menu.clone(), items.swap_remove(index)));
            }
        }
        anchors
    }

    fn clear(&mut self) {
        self.repeats = None;
        for entry in self.entries.drain(..) {
            // SAFETY: AppKit's target is non-retaining. Clear targets recursively through any
            // nested submenus before releasing our targets, even if a currently tracking menu
            // keeps removed items alive.
            unsafe { clear_item_targets(&entry.item) };
            entry.menu.remove_item(&entry.item);
        }
        // A menu the standard items joined stays for them.
        for (root, top) in self.tops.drain(..) {
            super::default_macos::remove_top_if_empty_objc(&root, &top);
        }
        self.targets.clear();
        DOCK.with(|slot| *slot.borrow_mut() = None);
        // SAFETY: `Native` is `!Send` and constructed only on the main thread.
        let app = unsafe { NSApplication::shared_application() };
        super::default_macos::sync_standard_objc(&app);
    }

    #[doc(hidden)] pub fn set(&mut self, descriptions: &[Description], sink: Sink) -> Result<(), MenuError> {
        // SAFETY: `Native` is `!Send` and constructed only on the main thread.
        let app = unsafe { NSApplication::shared_application() };
        if descriptions.iter().any(|d| d.meta.location == Location::Dock) {
            install_dock_hook()?;
        }
        // Construct all items, nested submenus, and targets before removing the previous snapshot.
        let mut new_targets = Vec::new();
        let prepared: Vec<_> = descriptions
            .iter()
            .map(|d| {
                // SAFETY: main thread; `new_targets` will outlive the built items.
                // Depth 1: root (0) -> top-level menu (1) -> children (2..=MAX_SUBMENU_DEPTH).
                let item = unsafe { build_item(d, true, 1, &sink, &mut new_targets) };
                (d, item)
            })
            .collect();
        let trailing = self.trailing_anchors();
        self.clear();
        // Ensure the default menu bar exists before `adding` releases yieldable keys (including
        // built-in Quit's ⌘Q), so a custom item claiming ⌘Q never collides with `terminate:`.
        if descriptions.iter().any(|d| d.meta.location != Location::Dock) {
            let _ = super::ensure_default_menu(&app);
        }
        let mut repeated = Vec::new();
        super::default_macos::adding_objc(&app, || {
            let mut last_app_item: Option<Retained<NSMenuItem>> = None;
            let mut custom_about = false;
            // Items placed so far by id, and the last one placed after each anchor.
            let mut placed: Vec<(&str, Retained<NSMenuItem>)> = Vec::new();
            let mut chained: Vec<(&str, Retained<NSMenuItem>)> = Vec::new();
            for (d, item) in prepared {
                if d.meta.replaces_about {
                    item.set_tag(super::default_macos::ABOUT_REPLACEMENT);
                }
                let location = &d.meta.location;
                let menu = if *location == Location::Dock {
                    DOCK.with(|slot| {
                        slot.borrow_mut()
                            .get_or_insert_with(|| {
                                // SAFETY: `Native` is `!Send` and lives on the main thread.
                                unsafe { NSMenu::new() }
                            })
                            .clone()
                    })
                } else {
                    let root = super::ensure_default_menu(&app);
                    // An app-supplied empty root is preserved. Reserve its first slot for
                    // the app menu even when a named-menu item appears first in the snapshot.
                    if root.number_of_items() == 0 {
                        self.add_top(&root, "Application");
                    }
                    match location {
                        Location::App => {
                            if let Some(first) = (root.number_of_items() > 0)
                                .then(|| root.item_at_index(0))
                                .flatten()
                                .and_then(|i| i.submenu())
                            {
                                first
                            } else {
                                self.add_top(&root, "Application")
                            }
                        }
                        Location::Named(name) => {
                            let existing = (0..root.number_of_items())
                                .filter_map(|i| root.item_at_index(i))
                                .find(|i| super::default_macos::name(i) == *name)
                                .and_then(|i| i.submenu());
                            existing.unwrap_or_else(|| self.add_top(&root, name))
                        }
                        Location::Dock => unreachable!(),
                        _ => continue,
                    }
                };
                let mut appended = false;
                if d.meta.replaces_about {
                    // SAFETY: index `0` is always in `0..=number_of_items()`, `item` is unattached.
                    unsafe { menu.insert_item_at_index(&item, 0) };
                    custom_about = true;
                } else if insert_after_anchor(
                    &menu,
                    d.meta.after.as_deref(),
                    &item,
                    &placed,
                    &mut chained,
                ) {
                    // Inserted after its anchor; the helper kept the chain in order.
                } else if *location == Location::App {
                    // App items follow the app menu's About item (custom or standard), where
                    // AppKit apps list Check for Updates… and Settings…; an app menu without
                    // one takes them first.
                    let index = last_app_item
                        .as_ref()
                        .map(|prev| menu_index_of_item(&menu, prev))
                        .filter(|&i| i >= 0)
                        .map(|i| i + 1)
                        .unwrap_or_else(|| {
                            let first =
                                (menu.number_of_items() > 0).then(|| menu.item_at_index(0)).flatten();
                            let about = custom_about
                                || first.and_then(|i| item_action(&i))
                                    == Some(sel!(orderFrontStandardAboutPanel:));
                            isize::from(about)
                        });
                    // SAFETY: `index` is within `0..=menu.number_of_items()`, `item` is unattached.
                    unsafe { menu.insert_item_at_index(&item, index) };
                    last_app_item = Some(item.clone());
                } else {
                    if let Some(index) = trailing
                        .iter()
                        .find(|(m, _)| ptr::eq(m.as_ptr(), menu.as_ptr()))
                        .map(|(_, before)| menu_index_of_item(&menu, before))
                        .filter(|&i| i >= 0 && i <= menu.number_of_items())
                    {
                        // SAFETY: `index` is verified in `0..=menu.number_of_items()`, and `item`
                        // is unattached.
                        unsafe { menu.insert_item_at_index(&item, index) };
                    } else {
                        menu.add_item(&item);
                    }
                    appended = true;
                }
                if !matches!(d.kind, EntryKind::Separator) {
                    placed.push((&d.meta.id, item.clone()));
                }
                if *location != Location::Dock {
                    collect_repeats(&item, &mut repeated);
                }
                self.entries.push(Entry { menu, item, appended });
            }
        });
        self.targets = new_targets;
        self.repeats = super::repeat_macos::Monitor::new(repeated);
        // Each menu reads the app's way; the bar keeps the system's order of its menus.
        if let Some(root) = app.main_menu() {
            for top in (0..root.number_of_items())
                .filter_map(|i| root.item_at_index(i))
                .filter_map(|i| i.submenu())
            {
                super::set_layout_direction(&top);
            }
        }
        let dock = DOCK.with(|slot| slot.borrow().clone());
        if let Some(dock) = dock {
            super::set_layout_direction(&dock);
        }
        Ok(())
    }

    fn add_top(&mut self, root: &Retained<NSMenu>, name: &str) -> Retained<NSMenu> {
        let (top, menu) = super::default_macos::add_top_objc(root, name);
        self.tops.push((root.clone(), top));
        menu
    }
}

/// Builds one `NSMenuItem` (leaf action, separator, or recursive submenu), appending every
/// created `MenuTarget` to `targets`. `ancestors_enabled` is false whenever an enclosing submenu
/// is disabled, so nested targets refuse to validate or fire even via key equivalents.
unsafe fn build_item(
    d: &Description,
    ancestors_enabled: bool,
    depth: usize,
    sink: &Sink,
    targets: &mut Vec<Retained<MenuTarget>>,
) -> Retained<NSMenuItem> {
    match &d.kind {
        EntryKind::Separator => {
            // SAFETY: caller guarantees main-thread execution.
            unsafe { NSMenuItem::separator_item() }
        }
        EntryKind::Action => {
            let effective_enabled = ancestors_enabled && d.meta.enabled;
            let target = MenuTarget::new(Action {
                id: d.meta.id.clone(),
                enabled: effective_enabled,
                keys_first: d.meta.keys_first,
                sink: sink.clone(),
            });
            // SAFETY: caller guarantees main-thread execution; `target` is kept in `targets`
            // until `clear_item_targets` detaches it.
            let item = unsafe {
                NSMenuItem::with_title_action_key_equivalent(
                    &NSString::from_str(&d.meta.title),
                    Some(sel!(runeMenuAction:)),
                    &NSString::from_str(""),
                )
            };
            // SAFETY: `target` implements `runeMenuAction:` and outlives this item binding.
            unsafe { item.set_target(Some(target.as_any_object())) };
            item.set_enabled(effective_enabled);
            item.set_state(if d.meta.checked { 1 } else { 0 });
            // SAFETY: `item` is a live `NSMenuItem`; `-setAlternate:` takes `BOOL`.
            unsafe {
                let (): () = msg_send![&item, setAlternate: objc_bool(d.meta.alternate)];
            }
            super::set_key_equivalent(&item, d.meta.equivalent.as_ref());
            apply_badge(&item, &d.meta.title, d.meta.badge.as_deref());
            targets.push(target);
            item
        }
        EntryKind::Submenu(children) => {
            let effective_enabled = ancestors_enabled && d.meta.enabled;
            let title = NSString::from_str(&d.meta.title);
            // SAFETY: caller guarantees main-thread execution.
            let submenu = unsafe { NSMenu::new() };
            submenu.set_title(&title);
            submenu.set_autoenables_items(false);
            if depth < super::MAX_SUBMENU_DEPTH {
                let mut placed: Vec<(&str, Retained<NSMenuItem>)> = Vec::new();
                let mut chained: Vec<(&str, Retained<NSMenuItem>)> = Vec::new();
                for child in children {
                    // SAFETY: caller guarantees main-thread execution.
                    let ns_child = unsafe { build_item(child, effective_enabled, depth + 1, sink, targets) };
                    if !insert_after_anchor(
                        &submenu,
                        child.meta.after.as_deref(),
                        &ns_child,
                        &placed,
                        &mut chained,
                    ) {
                        submenu.add_item(&ns_child);
                    }
                    if !matches!(child.kind, EntryKind::Separator) {
                        placed.push((&child.meta.id, ns_child));
                    }
                }
            }
            // SAFETY: caller guarantees main-thread execution.
            let item = unsafe { NSMenuItem::new() };
            item.set_title(&title);
            item.set_submenu(Some(&submenu));
            item.set_enabled(effective_enabled);
            item.set_state(if d.meta.checked { 1 } else { 0 });
            // SAFETY: `item` is a live `NSMenuItem`; `-setAlternate:` takes `BOOL`.
            unsafe {
                let (): () = msg_send![&item, setAlternate: objc_bool(d.meta.alternate)];
            }
            apply_badge(&item, &d.meta.title, d.meta.badge.as_deref());
            item
        }
    }
}

fn apply_badge(item: &NSMenuItem, title: &str, badge: Option<&str>) {
    let Some(badge) = badge.filter(|b| !b.is_empty()) else { return };
    #[cfg(feature = "desktop-shell")]
    let applied = crate::popup_menu::macos::set_badge(item, badge);
    #[cfg(not(feature = "desktop-shell"))]
    let applied = false;
    if !applied {
        let fallback = crate::popup_menu::format_title_with_badge(title, Some(badge));
        item.set_title(&NSString::from_str(&fallback));
    }
}

/// Detaches targets and actions iteratively through any nested submenus before releasing
/// `Native::targets`. Shared with `popup_menu::macos`.
#[doc(hidden)] pub unsafe fn clear_item_targets(item: &NSMenuItem) {
    // SAFETY: main-thread AppKit items; indices are bounded by `number_of_items`.
    unsafe {
        let mut stack = Vec::new();
        if let Some(submenu) = item.submenu() {
            for i in 0..submenu.number_of_items() {
                if let Some(child) = submenu.item_at_index(i) {
                    stack.push(child);
                }
            }
        }
        item.set_target(None);
        item.set_action(None);
        while let Some(cur) = stack.pop() {
            if let Some(submenu) = cur.submenu() {
                for i in 0..submenu.number_of_items() {
                    if let Some(child) = submenu.item_at_index(i) {
                        stack.push(child);
                    }
                }
            }
            cur.set_target(None);
            cur.set_action(None);
        }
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
    let Some((anchor, index)) = after.and_then(|anchor| {
        anchor_index(menu, anchor, placed, &chained[..]).map(|index| (anchor, index))
    }) else {
        return false;
    };
    // SAFETY: `0 <= index < menu.number_of_items()`, so `index + 1 <= number_of_items()`,
    // and `item` is not attached to any menu yet.
    unsafe { menu.insert_item_at_index(item, index + 1) };
    chained.retain(|(c, _)| *c != anchor);
    chained.push((anchor, item.clone()));
    true
}

/// Where `MenuItem::after`'s `anchor` is in `menu`: the last item already placed after it, else
/// this app's item with that id, else a native item with that AppKit action.
fn anchor_index(
    menu: &NSMenu,
    anchor: &str,
    placed: &[(&str, Retained<NSMenuItem>)],
    chained: &[(&str, Retained<NSMenuItem>)],
) -> Option<isize> {
    let index_of = |item: &NSMenuItem| Some(menu_index_of_item(menu, item)).filter(|&i| i >= 0);
    let find = |list: &[(&str, Retained<NSMenuItem>)]| {
        list.iter().filter(|(a, _)| *a == anchor).find_map(|(_, item)| index_of(item))
    };
    find(chained).or_else(|| find(placed)).or_else(|| {
        (0..menu.number_of_items()).find(|&i| {
            menu.item_at_index(i)
                .and_then(|item| item_action(&item))
                .is_some_and(|a| a.name().to_str() == Ok(anchor))
        })
    })
}

impl Drop for Native {
    fn drop(&mut self) {
        self.clear();
        OWNED.with(|owned| owned.set(false));
    }
}

fn collect_repeats(item: &Retained<NSMenuItem>, out: &mut Vec<super::repeat_macos::Item>) {
    if !super::repeat_macos::visible(item) {
        return;
    }
    if let Some(menu) = item.submenu() {
        for i in 0..menu.number_of_items() {
            if let Some(child) = menu.item_at_index(i) {
                collect_repeats(&child, out);
            }
        }
    } else if let Some(target) = item_target(item) {
        // SAFETY: `target` is a live ObjC object; verify class before casting to `MenuTarget`.
        let is_ours: BOOL =
            unsafe { msg_send![&target, isKindOfClass: ptr::from_ref(MenuTarget::class())] };
        if from_objc_bool(is_ours) {
            // SAFETY: verified `RuneNativeMenuTarget` via `isKindOfClass:`.
            let target: Retained<MenuTarget> = unsafe { target.cast::<MenuTarget>() };
            let Action { id, enabled, keys_first, sink } = target.ivars();
            if *keys_first {
                let run = enabled.then(|| {
                    let (id, sink) = (id.clone(), sink.clone());
                    Arc::new(move || sink(&id)) as super::repeat_macos::ActionFn
                });
                out.push((item.clone(), run));
            }
        }
    }
}
