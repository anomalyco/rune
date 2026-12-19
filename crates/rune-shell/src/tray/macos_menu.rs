//! AppKit `NSImage` and recursive `NSMenu` construction for the macOS tray backend (`macos.rs`).
//!
//! Keeps `MenuTarget` (action dispatch for root and nested submenu leaves), key-equivalent wiring
//! via `crate::native_menu::set_key_equivalent`, depth-bounded submenu construction, iterative
//! target detachment, and multi-scale premultiplied sRGB `NSImage` construction out of `macos.rs`.

#![allow(unsafe_code)]

use std::cell::{RefCell, UnsafeCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::marker::{PhantomData, PhantomPinned};
use std::sync::OnceLock;
use std::{mem, ptr};

use rune_objc::app_kit::{
    NSBitmapFormat, NSBitmapImageRep, NSColorSpace, NSDeviceRGBColorSpace, NSImage, NSMenu,
    NSMenuItem,
};
use rune_objc::{
    AnyObject, Class, Imp, NSInteger, NSSize, NSString, ObjcObject, RefType, Retained, Sel,
    autoreleasepool, class, ivar_ptr_mut, msg_send, msg_send_super, register_once, sel,
};

use super::super::menu_diff::{ItemPatch, MenuNode, MenuOp, plan_menu_diff, snapshot_menu};
use super::super::{
    Handler, MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayBitmapRef, TrayError, TrayEvent, TrayIcon,
    TrayItem, macos_resolved_point_size, premultiply_rgba,
};
use super::dispatch_event;
use crate::Shortcut;

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct MenuEntry {
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub enabled: bool,
}

#[doc(hidden)] pub struct MenuIvars {
    #[doc(hidden)] pub entries: RefCell<Vec<MenuEntry>>,
    #[doc(hidden)] pub on_event: Handler,
}

#[repr(C)]
#[doc(hidden)] pub struct MenuTarget {
    #[doc(hidden)] pub _priv: [u8; 0],
    #[doc(hidden)] pub _opaque: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
}

// SAFETY: `MenuTarget` is a `#[repr(C)]` align-1 zero-sized opaque Objective-C wrapper.
unsafe impl RefType for MenuTarget {}
// SAFETY: `MenuTarget` represents a live instance of `RuneTrayMenuTarget`.
unsafe impl ObjcObject for MenuTarget {}

impl MenuTarget {
    #[doc(hidden)] pub fn class() -> &'static Class {
        static CLS: OnceLock<&'static Class> = OnceLock::new();
        register_once(&CLS, class!(NSObject), c"RuneTrayMenuTarget", |builder| {
            // SAFETY: `_state` holds a `Box<MenuIvars>` raw pointer (`^v`), zero-initialized by
            // `alloc` and reclaimed once in `dealloc`.
            assert!(unsafe { builder.add_ivar::<*mut c_void>(c"_state", c"^v") });
            // SAFETY: function pointer signatures match their Objective-C selector encodings.
            unsafe {
                let pick = mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(tray_menu_target_pick);
                let dealloc = mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    tray_menu_target_dealloc,
                );
                assert!(builder.add_method(sel!(runeTrayMenuPick:), pick, c"v@:@"));
                assert!(builder.add_method(sel!(dealloc), dealloc, c"v@:"));
            }
        })
    }

    #[doc(hidden)] pub fn new(ivars: MenuIvars) -> Retained<Self> {
        let cls = Self::class();
        // SAFETY: `cls` is a registered `NSObject` subclass; `alloc`/`init` returns `+1` or null.
        let raw: *mut AnyObject = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, init]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        let target: Retained<Self> = unsafe { Retained::from_retained(raw.cast::<Self>()) }
            .expect("RuneTrayMenuTarget alloc/init returned NULL");
        let boxed = Box::into_raw(Box::new(ivars)).cast::<c_void>();
        // SAFETY: `_state` is a registered `*mut c_void` ivar, initially null; `dealloc` frees it once.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(target.as_ptr().cast::<AnyObject>(), c"_state")
                .expect("missing _state ivar");
            ptr::write(slot, boxed);
        }
        target
    }

    #[doc(hidden)] pub fn retain(&self) -> Retained<Self> {
        // SAFETY: `self` is a valid live `RuneTrayMenuTarget` instance.
        unsafe { Retained::retain_raw(ptr::from_ref(self).cast_mut()) }
            .expect("objc_retain returned NULL for live MenuTarget")
    }

    #[doc(hidden)] pub fn ivars(&self) -> &MenuIvars {
        // SAFETY: `_state` is written once in `new` before `self` is exposed and remains immutable
        // until `dealloc` runs after the final release.
        unsafe {
            let slot = ivar_ptr_mut::<*mut c_void>(ptr::from_ref(self).cast_mut().cast(), c"_state")
                .expect("missing _state ivar");
            let raw = ptr::read(slot);
            assert!(!raw.is_null(), "RuneTrayMenuTarget _state was null");
            &*raw.cast::<MenuIvars>()
        }
    }

    #[doc(hidden)] pub fn as_any_object(&self) -> &AnyObject {
        // SAFETY: `Self` and `AnyObject` are both align-1 zero-sized opaque Objective-C wrappers.
        unsafe { &*ptr::from_ref(self).cast::<AnyObject>() }
    }
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn tray_menu_target_pick(
    this: *mut AnyObject,
    _cmd: Sel,
    sender: *mut AnyObject,
) {
    if this.is_null() || sender.is_null() {
        return;
    }
    // SAFETY: AppKit invokes `runeTrayMenuPick:` on a live `RuneTrayMenuTarget` with a live `NSMenuItem`.
    let (target, sender) =
        unsafe { (&*this.cast::<MenuTarget>(), &*sender.cast::<NSMenuItem>()) };
    // AppKit's item target doesn't retain this; `ButtonTarget::last_menu` (or
    // `attached_menu`) does, and a callback that drops the tray releases it, so keep it
    // alive until the pick returns.
    let _keep = target.retain();
    let tag = sender.tag();
    let picked = usize::try_from(tag)
        .ok()
        .and_then(|i| target.ivars().entries.borrow().get(i).cloned())
        .filter(|entry| entry.enabled)
        .map(|entry| entry.id);
    if let Some(id) = picked {
        let on_event = target.ivars().on_event.clone();
        dispatch_event(&on_event, TrayEvent::Menu(id));
    }
}

#[doc(hidden)] pub unsafe extern "C-unwind" fn tray_menu_target_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `dealloc` runs once on a `RuneTrayMenuTarget` whose retain count reached zero;
    // null the ivar before dropping `MenuIvars`, then forward to `-[NSObject dealloc]`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, c"_state") {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<MenuIvars>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct BitmapLayout {
    #[doc(hidden)] pub w: isize,
    #[doc(hidden)] pub h: isize,
    #[doc(hidden)] pub row_bytes: isize,
}

#[doc(hidden)] pub fn validate_icon_layout(
    icon: &TrayIcon,
    thickness: f64,
) -> Result<(f64, f64, Vec<BitmapLayout>), TrayError> {
    if let Some(size) = icon.point_size {
        let (w, h) = size.as_f64();
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Err(TrayError::Backend(
                "tray icon point size must be finite and positive".into(),
            ));
        }
    }
    let Some((pt_w, pt_h)) = macos_resolved_point_size(icon, thickness) else {
        return Err(TrayError::Backend("tray icon dimensions must be non-zero".into()));
    };
    let mut layouts = Vec::with_capacity(icon.bitmap_count());
    for bitmap in icon.bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            return Err(TrayError::Backend("tray icon dimensions must be non-zero".into()));
        }
        let w = isize::try_from(bitmap.width)
            .map_err(|_| TrayError::Backend("tray icon width overflow".into()))?;
        let h = isize::try_from(bitmap.height)
            .map_err(|_| TrayError::Backend("tray icon height overflow".into()))?;
        let row_bytes = w
            .checked_mul(4)
            .ok_or_else(|| TrayError::Backend("tray icon row size overflow".into()))?;
        let expected = usize::try_from(h)
            .ok()
            .and_then(|rows| usize::try_from(row_bytes).ok()?.checked_mul(rows));
        if expected != Some(bitmap.rgba.len()) {
            return Err(TrayError::Backend("tray icon size doesn't match its pixels".into()));
        }
        layouts.push(BitmapLayout { w, h, row_bytes });
    }
    Ok((pt_w, pt_h, layouts))
}

#[doc(hidden)] pub fn make_bitmap_rep(
    bitmap: TrayBitmapRef<'_>,
    layout: BitmapLayout,
    point_size: NSSize,
) -> Result<Retained<NSBitmapImageRep>, TrayError> {
    // SAFETY: `NSDeviceRGBColorSpace` is an immutable AppKit `NSString *` constant.
    let color_space = unsafe { NSString::retain_ptr(NSDeviceRGBColorSpace) }
        .ok_or_else(|| TrayError::Backend("NSDeviceRGBColorSpace was NULL".into()))?;
    // SAFETY: null planes asks `NSBitmapImageRep` to allocate its own `width × height × 4` buffer.
    let rep = unsafe {
        NSBitmapImageRep::with_bitmap_data_planes_format(
            ptr::null_mut(),
            layout.w,
            layout.h,
            8,
            4,
            true,
            false,
            &color_space,
            NSBitmapFormat::empty(),
            layout.row_bytes,
            32,
        )
    }
    .ok_or_else(|| TrayError::Backend("could not allocate tray bitmap".into()))?;
    let data = rep.bitmap_data();
    // SAFETY: `rep` is a live `NSBitmapImageRep`; `-bytesPerRow` returns `NSInteger`.
    let stride: NSInteger = unsafe { msg_send![&rep, bytesPerRow] };
    if data.is_null() || stride < layout.row_bytes {
        return Err(TrayError::Backend("tray bitmap has no pixel buffer".into()));
    }
    let src_row_bytes = bitmap.width as usize * 4;
    for (y, row) in bitmap.rgba.chunks_exact(src_row_bytes).enumerate() {
        // SAFETY: `rep` owns `layout.h` rows of `stride >= src_row_bytes` bytes starting at `data`.
        let dst =
            unsafe { std::slice::from_raw_parts_mut(data.offset(y as isize * stride), src_row_bytes) };
        premultiply_rgba(row, dst);
    }
    let rep = rep.by_retagging_with_color_space(&NSColorSpace::srgb()).unwrap_or(rep);
    // SAFETY: `rep` is a live `NSBitmapImageRep`; `-setSize:` takes `NSSize`.
    unsafe {
        let (): () = msg_send![&rep, setSize: point_size];
    }
    Ok(rep)
}

/// Builds a premultiplied sRGB `NSImage` with one `NSBitmapImageRep` per bitmap on `icon`, all
/// sized in points to `icon.point_size` (if set) or `thickness` high preserving the primary
/// bitmap's aspect ratio. AppKit picks the matching representation for each display's scale.
#[doc(hidden)] pub fn make_image(
    icon: &TrayIcon,
    thickness: f64,
    description: &str,
) -> Result<Retained<NSImage>, TrayError> {
    let (pt_w, pt_h, layouts) = validate_icon_layout(icon, thickness)?;
    autoreleasepool(|| {
        let point_size = NSSize::new(pt_w, pt_h);
        let image = NSImage::with_size(point_size);
        for (bitmap, layout) in icon.bitmaps().zip(layouts) {
            let rep = make_bitmap_rep(bitmap, layout, point_size)?;
            image.add_representation(&rep);
        }
        image.set_template(icon.template);
        if !description.is_empty() {
            let desc = NSString::from_str(description);
            // SAFETY: `image` is a live `NSImage`; `-setAccessibilityDescription:` takes nullable `NSString *`.
            unsafe {
                let (): () = msg_send![&image, setAccessibilityDescription: desc.as_objc_ptr()];
            }
        }
        Ok(image)
    })
}

#[doc(hidden)] pub fn collect_menu_entries(
    items: &[TrayItem],
    depth: usize,
    ancestors_enabled: bool,
    entries: &mut Vec<MenuEntry>,
) {
    for item in items {
        match item.resolve() {
            ResolvedTrayItem::Action { id, enabled, .. }
            | ResolvedTrayItem::Check { id, enabled, .. } => {
                entries.push(MenuEntry { id: id.to_owned(), enabled: ancestors_enabled && enabled });
            }
            ResolvedTrayItem::Submenu { enabled, items: children, .. } => {
                if depth < MAX_SUBMENU_DEPTH {
                    collect_menu_entries(children, depth + 1, ancestors_enabled && enabled, entries);
                }
            }
            ResolvedTrayItem::Separator => {}
        }
    }
}

#[doc(hidden)] pub fn add_menu_items(
    menu: &NSMenu,
    items: &[TrayItem],
    depth: usize,
    ancestors_enabled: bool,
    target_obj: &AnyObject,
    tag: &mut isize,
) {
    menu.set_autoenables_items(false);
    crate::native_menu::set_layout_direction(menu);
    for item in items {
        match item.resolve() {
            ResolvedTrayItem::Action { label, enabled, shortcut, .. } => {
                let effective = ancestors_enabled && enabled;
                let ns_item = make_menu_item(label, effective, None, shortcut, target_obj, *tag);
                *tag += 1;
                menu.add_item(&ns_item);
            }
            ResolvedTrayItem::Check { label, enabled, checked, shortcut, .. } => {
                let effective = ancestors_enabled && enabled;
                let ns_item =
                    make_menu_item(label, effective, Some(checked), shortcut, target_obj, *tag);
                *tag += 1;
                menu.add_item(&ns_item);
            }
            ResolvedTrayItem::Submenu { label, enabled, items: children } => {
                let effective = ancestors_enabled && enabled;
                let title = NSString::from_str(label);
                // SAFETY: caller guarantees main-thread execution.
                let submenu = unsafe { NSMenu::new() };
                submenu.set_title(&title);
                if depth < MAX_SUBMENU_DEPTH {
                    add_menu_items(&submenu, children, depth + 1, effective, target_obj, tag);
                } else {
                    submenu.set_autoenables_items(false);
                    crate::native_menu::set_layout_direction(&submenu);
                }
                // SAFETY: caller guarantees main-thread execution.
                let ns_item = unsafe { NSMenuItem::new() };
                ns_item.set_title(&title);
                ns_item.set_submenu(Some(&submenu));
                ns_item.set_enabled(effective);
                menu.add_item(&ns_item);
            }
            ResolvedTrayItem::Separator => {
                // SAFETY: caller guarantees main-thread execution.
                let sep = unsafe { NSMenuItem::separator_item() };
                menu.add_item(&sep);
            }
        }
    }
}

#[doc(hidden)] pub fn populate_menu(
    menu: &NSMenu,
    items: &[TrayItem],
    on_event: Handler,
) -> Retained<MenuTarget> {
    let mut entries = Vec::new();
    collect_menu_entries(items, 0, true, &mut entries);
    let target = MenuTarget::new(MenuIvars { entries: RefCell::new(entries), on_event });
    let mut tag = 0isize;
    add_menu_items(menu, items, 0, true, target.as_any_object(), &mut tag);
    target
}

#[doc(hidden)] pub fn build_menu(
    items: &[TrayItem],
    on_event: Handler,
) -> (Retained<NSMenu>, Retained<MenuTarget>) {
    // SAFETY: caller guarantees main-thread execution.
    let menu = unsafe { NSMenu::new() };
    let target = populate_menu(&menu, items, on_event);
    (menu, target)
}

#[doc(hidden)] pub fn make_menu_item(
    label: &str,
    enabled: bool,
    checked: Option<bool>,
    shortcut: Option<&Shortcut>,
    target_obj: &AnyObject,
    tag: isize,
) -> Retained<NSMenuItem> {
    // SAFETY: main-thread `NSMenuItem`; `target` is kept alive in `ButtonTarget::last_menu` (or
    // `attached_menu`) until replaced or removed, and `clear_menu_targets` clears it before release.
    let ns_item = unsafe {
        NSMenuItem::with_title_action_key_equivalent(
            &NSString::from_str(label),
            Some(sel!(runeTrayMenuPick:)),
            &NSString::from_str(""),
        )
    };
    // SAFETY: `target_obj` responds to `runeTrayMenuPick:`.
    unsafe { ns_item.set_target(Some(target_obj)) };
    ns_item.set_tag(tag);
    ns_item.set_enabled(enabled);
    if let Some(is_checked) = checked {
        ns_item.set_state(if is_checked { 1 } else { 0 });
    }
    crate::native_menu::set_key_equivalent(&ns_item, shortcut);
    ns_item
}

fn tag_to_ns(tag: usize) -> NSInteger {
    NSInteger::try_from(tag).unwrap_or(NSInteger::MAX)
}

fn notify_item_changed(menu: &NSMenu, item: &NSMenuItem) {
    // SAFETY: `menu` is a live `NSMenu` and `item` is its member `NSMenuItem` on the main
    // thread; `-[NSMenu itemChanged:]` is a public AppKit method (macOS 10.0+) that updates the
    // item's presentation without re-entering `menuNeedsUpdate:`.
    unsafe {
        let (): () = msg_send![menu.as_objc_ptr(), itemChanged: item.as_ptr()];
    }
}

fn menu_shape_matches(menu: &NSMenu, nodes: &[MenuNode]) -> bool {
    if usize::try_from(menu.number_of_items()).ok() != Some(nodes.len()) {
        return false;
    }
    for (i, node) in nodes.iter().enumerate() {
        let Ok(idx) = NSInteger::try_from(i) else { return false };
        let Some(item) = menu.item_at_index(idx) else { return false };
        match node {
            MenuNode::Separator => {
                if !item.is_separator_item() {
                    return false;
                }
            }
            MenuNode::Submenu { children, .. } => {
                let Some(sub) = item.submenu() else { return false };
                if !menu_shape_matches(&sub, children) {
                    return false;
                }
            }
            MenuNode::Action { .. } | MenuNode::Check { .. } => {
                if item.is_separator_item() || item.submenu().is_some() {
                    return false;
                }
            }
        }
    }
    true
}

fn build_node_item(node: &MenuNode, target_obj: &AnyObject) -> Retained<NSMenuItem> {
    match node {
        MenuNode::Action { label, enabled, shortcut, tag, .. } => {
            make_menu_item(label, *enabled, None, shortcut.as_ref(), target_obj, tag_to_ns(*tag))
        }
        MenuNode::Check { label, enabled, checked, shortcut, tag, .. } => make_menu_item(
            label,
            *enabled,
            Some(*checked),
            shortcut.as_ref(),
            target_obj,
            tag_to_ns(*tag),
        ),
        MenuNode::Submenu { label, enabled, children } => {
            let title = NSString::from_str(label);
            // SAFETY: caller guarantees main-thread execution.
            let submenu = unsafe { NSMenu::new() };
            submenu.set_title(&title);
            submenu.set_autoenables_items(false);
            crate::native_menu::set_layout_direction(&submenu);
            for child in children {
                let ns_child = build_node_item(child, target_obj);
                submenu.add_item(&ns_child);
            }
            // SAFETY: caller guarantees main-thread execution.
            let ns_item = unsafe { NSMenuItem::new() };
            ns_item.set_title(&title);
            ns_item.set_submenu(Some(&submenu));
            ns_item.set_enabled(*enabled);
            ns_item
        }
        MenuNode::Separator => {
            // SAFETY: caller guarantees main-thread execution.
            unsafe { NSMenuItem::separator_item() }
        }
    }
}

fn apply_ops(menu: &NSMenu, ops: &[MenuOp], new_nodes: &[MenuNode], target_obj: &AnyObject) {
    for op in ops {
        match op {
            MenuOp::UpdateInPlace { index, patch: ItemPatch::Leaf(patch) } => {
                let Ok(idx) = NSInteger::try_from(*index) else { continue };
                let Some(item) = menu.item_at_index(idx) else { continue };
                if let Some(ref label) = patch.label {
                    item.set_title(&NSString::from_str(label));
                }
                if let Some(enabled) = patch.enabled {
                    item.set_enabled(enabled);
                }
                if let Some(checked) = patch.checked {
                    item.set_state(if checked { 1 } else { 0 });
                }
                if let Some(ref shortcut) = patch.shortcut {
                    crate::native_menu::set_key_equivalent(&item, shortcut.as_ref());
                }
                if let Some(tag) = patch.tag {
                    item.set_tag(tag_to_ns(tag));
                }
                if patch.is_visual() {
                    notify_item_changed(menu, &item);
                }
            }
            MenuOp::UpdateInPlace { index, patch: ItemPatch::Submenu(patch) } => {
                let Ok(idx) = NSInteger::try_from(*index) else { continue };
                let Some(item) = menu.item_at_index(idx) else { continue };
                let submenu = item.submenu();
                let mut header_changed = false;
                if let Some(ref label) = patch.label {
                    let title = NSString::from_str(label);
                    item.set_title(&title);
                    if let Some(ref sub) = submenu {
                        sub.set_title(&title);
                    }
                    header_changed = true;
                }
                if let Some(enabled) = patch.enabled {
                    item.set_enabled(enabled);
                    header_changed = true;
                }
                if !patch.children.is_empty()
                    && let Some(ref sub) = submenu
                    && let Some(MenuNode::Submenu { children, .. }) = new_nodes.get(*index)
                {
                    apply_ops(sub, &patch.children, children, target_obj);
                }
                if header_changed {
                    notify_item_changed(menu, &item);
                }
            }
            MenuOp::Replace { index } => {
                let Ok(idx) = NSInteger::try_from(*index) else { continue };
                let Some(node) = new_nodes.get(*index) else { continue };
                if let Some(old_item) = menu.item_at_index(idx) {
                    clear_menu_item_targets(&old_item);
                    menu.remove_item(&old_item);
                }
                let new_item = build_node_item(node, target_obj);
                let insert_idx = idx.min(menu.number_of_items());
                // SAFETY: `0 <= insert_idx <= menu.number_of_items()` and `new_item` is freshly
                // allocated with no owning menu.
                unsafe { menu.insert_item_at_index(&new_item, insert_idx) };
            }
            MenuOp::Insert { index } => {
                let Ok(idx) = NSInteger::try_from(*index) else { continue };
                let Some(node) = new_nodes.get(*index) else { continue };
                let new_item = build_node_item(node, target_obj);
                let count = menu.number_of_items();
                if idx >= count {
                    menu.add_item(&new_item);
                } else {
                    // SAFETY: `0 <= idx < count == menu.number_of_items()` and `new_item` is
                    // freshly allocated with no owning menu.
                    unsafe { menu.insert_item_at_index(&new_item, idx) };
                }
            }
            MenuOp::Remove { index } => {
                let Ok(idx) = NSInteger::try_from(*index) else { continue };
                if let Some(old_item) = menu.item_at_index(idx) {
                    clear_menu_item_targets(&old_item);
                    menu.remove_item(&old_item);
                }
            }
        }
    }
}

/// Reconciles a live `NSMenu` and its `MenuTarget` dispatch table against `items` in place on the
/// main thread, updating only changed properties on matching-kind items so an open menu keeps its
/// hover and keyboard highlight. Falls back to rebuilding when `menu`'s shape no longer matches
/// `old_nodes`.
///
/// Callers must serialize reentrant invocations (via `ButtonIvars::reconciling` in `apply_menu`)
/// so synchronous `NSMenu` notifications cannot interleave mutations with the dispatch-table swap.
#[doc(hidden)] pub fn reconcile_menu(
    menu: &NSMenu,
    old_nodes: &[MenuNode],
    items: &[TrayItem],
    target: &MenuTarget,
) -> Vec<MenuNode> {
    let new_nodes = snapshot_menu(items);
    let shape_ok = menu_shape_matches(menu, old_nodes);
    if shape_ok && old_nodes == new_nodes.as_slice() {
        return new_nodes;
    }
    let mut new_entries = Vec::new();
    collect_menu_entries(items, 0, true, &mut new_entries);
    if shape_ok {
        let ops = plan_menu_diff(old_nodes, &new_nodes);
        apply_ops(menu, &ops, &new_nodes, target.as_any_object());
    } else {
        clear_menu_targets(menu);
        menu.remove_all_items();
        let mut tag = 0isize;
        add_menu_items(menu, items, 0, true, target.as_any_object(), &mut tag);
    }
    let old_entries = mem::replace(&mut *target.ivars().entries.borrow_mut(), new_entries);
    drop(old_entries);
    new_nodes
}

/// Clears `target` and `action` on `item` and across any nested submenu descendants before
/// detaching or removing it from a menu.
#[doc(hidden)] pub fn clear_menu_item_targets(item: &NSMenuItem) {
    if let Some(submenu) = item.submenu() {
        clear_menu_targets(&submenu);
    }
    // SAFETY: main-thread menu item; clearing target/action prevents sends after removal.
    unsafe {
        item.set_target(None);
        item.set_action(None);
    }
}

/// Iteratively clears `target` and `action` on every item in `root` and all nested submenus,
/// guarding against cycles via visited pointer identity.
#[doc(hidden)] pub fn clear_menu_targets(root: &NSMenu) {
    // SAFETY: `root` is a valid live `NSMenu`.
    let retained = unsafe { Retained::retain_raw(root.as_ptr()) }.expect("retain NSMenu");
    let mut stack = vec![retained];
    let mut visited: HashSet<*const NSMenu> = HashSet::new();
    while let Some(menu) = stack.pop() {
        if !visited.insert(menu.as_ptr().cast_const()) {
            continue;
        }
        for i in 0..menu.number_of_items() {
            let Some(item) = menu.item_at_index(i) else { continue };
            if let Some(submenu) = item.submenu() {
                stack.push(submenu);
            }
            // SAFETY: main-thread menu item; clearing target/action prevents sends after release.
            unsafe {
                item.set_target(None);
                item.set_action(None);
            }
        }
    }
}
