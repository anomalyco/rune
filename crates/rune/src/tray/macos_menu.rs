//! AppKit `NSImage` and recursive `NSMenu` construction for the macOS tray backend (`macos.rs`).
//!
//! Keeps `MenuTarget` (action dispatch for root and nested submenu leaves), key-equivalent wiring
//! via `crate::native_menu::set_key_equivalent`, depth-bounded submenu construction, iterative
//! target detachment, and multi-scale premultiplied sRGB `NSImage` construction out of `macos.rs`.

#![allow(unsafe_code)]

use std::collections::HashSet;

use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::Retained,
    runtime::AnyObject,
    sel,
};
use objc2_app_kit::{
    NSBitmapFormat, NSBitmapImageRep, NSColorSpace, NSDeviceRGBColorSpace, NSImage, NSMenu,
    NSMenuItem,
};
use objc2_foundation::{NSObject, NSSize, NSString};

use super::dispatch_event;
use super::super::{
    Handler, MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayBitmapRef, TrayError, TrayEvent, TrayIcon,
    TrayItem, macos_resolved_point_size, premultiply_rgba,
};
use crate::Shortcut;

struct MenuEntry {
    id: String,
    enabled: bool,
}

pub(super) struct MenuIvars {
    entries: Vec<MenuEntry>,
    on_event: Handler,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneTrayMenuTarget"]
    #[ivars = MenuIvars]
    pub(super) struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(runeTrayMenuPick:))]
        fn pick(&self, sender: &NSMenuItem) {
            // AppKit's item target doesn't retain this; `ButtonTarget::last_menu` (or
            // `attached_menu`) does, and a callback that drops the tray releases it, so keep it
            // alive until the pick returns.
            let _keep = self.retain();
            let tag = sender.tag();
            let picked = usize::try_from(tag)
                .ok()
                .and_then(|i| self.ivars().entries.get(i))
                .filter(|entry| entry.enabled)
                .map(|entry| entry.id.clone());
            if let Some(id) = picked {
                let on_event = self.ivars().on_event.clone();
                dispatch_event(&on_event, TrayEvent::Menu(id));
            }
        }
    }
);

#[derive(Clone, Copy)]
pub(super) struct BitmapLayout {
    w: isize,
    h: isize,
    row_bytes: isize,
}

pub(super) fn validate_icon_layout(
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

fn make_bitmap_rep(
    bitmap: TrayBitmapRef<'_>,
    layout: BitmapLayout,
    point_size: NSSize,
) -> Result<Retained<NSBitmapImageRep>, TrayError> {
    // SAFETY: null planes asks NSBitmapImageRep to allocate its own width × height × 4 buffer;
    // NSDeviceRGBColorSpace is an immutable AppKit constant.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            layout.w,
            layout.h,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            NSBitmapFormat::empty(),
            layout.row_bytes,
            32,
        )
    }
    .ok_or_else(|| TrayError::Backend("could not allocate tray bitmap".into()))?;
    let data = rep.bitmapData();
    let stride = rep.bytesPerRow();
    if data.is_null() || stride < layout.row_bytes {
        return Err(TrayError::Backend("tray bitmap has no pixel buffer".into()));
    }
    let src_row_bytes = bitmap.width as usize * 4;
    for (y, row) in bitmap.rgba.chunks_exact(src_row_bytes).enumerate() {
        // SAFETY: `rep` owns `layout.h` rows of `stride >= src_row_bytes` bytes starting at `data`.
        let dst = unsafe {
            std::slice::from_raw_parts_mut(data.offset(y as isize * stride), src_row_bytes)
        };
        premultiply_rgba(row, dst);
    }
    let rep = rep
        .bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())
        .unwrap_or(rep);
    rep.setSize(point_size);
    Ok(rep)
}

/// Builds a premultiplied sRGB `NSImage` with one `NSBitmapImageRep` per bitmap on `icon`, all
/// sized in points to `icon.point_size` (if set) or `thickness` high preserving the primary
/// bitmap's aspect ratio. AppKit picks the matching representation for each display's scale.
pub(super) fn make_image(
    icon: &TrayIcon,
    thickness: f64,
    description: &str,
) -> Result<Retained<NSImage>, TrayError> {
    let (pt_w, pt_h, layouts) = validate_icon_layout(icon, thickness)?;
    objc2::rc::autoreleasepool(|_| {
        let point_size = NSSize::new(pt_w, pt_h);
        let image = NSImage::initWithSize(NSImage::alloc(), point_size);
        for (bitmap, layout) in icon.bitmaps().zip(layouts) {
            let rep = make_bitmap_rep(bitmap, layout, point_size)?;
            image.addRepresentation(&rep);
        }
        image.setTemplate(icon.template);
        if !description.is_empty() {
            image.setAccessibilityDescription(Some(&NSString::from_str(description)));
        }
        Ok(image)
    })
}

fn collect_menu_entries(
    items: &[TrayItem],
    depth: usize,
    ancestors_enabled: bool,
    entries: &mut Vec<MenuEntry>,
) {
    for item in items {
        match item.resolve() {
            ResolvedTrayItem::Action { id, enabled, .. }
            | ResolvedTrayItem::Check { id, enabled, .. } => {
                entries.push(MenuEntry {
                    id: id.to_owned(),
                    enabled: ancestors_enabled && enabled,
                });
            }
            ResolvedTrayItem::Submenu { enabled, items: children, .. } => {
                if depth < MAX_SUBMENU_DEPTH {
                    collect_menu_entries(
                        children,
                        depth + 1,
                        ancestors_enabled && enabled,
                        entries,
                    );
                }
            }
            ResolvedTrayItem::Separator => {}
        }
    }
}

fn add_menu_items(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    items: &[TrayItem],
    depth: usize,
    ancestors_enabled: bool,
    target_obj: &AnyObject,
    tag: &mut isize,
) {
    menu.setAutoenablesItems(false);
    crate::native_menu::set_layout_direction(menu);
    for item in items {
        match item.resolve() {
            ResolvedTrayItem::Action { label, enabled, shortcut, .. } => {
                let effective = ancestors_enabled && enabled;
                let ns_item =
                    make_menu_item(mtm, label, effective, None, shortcut, target_obj, *tag);
                *tag += 1;
                menu.addItem(&ns_item);
            }
            ResolvedTrayItem::Check { label, enabled, checked, shortcut, .. } => {
                let effective = ancestors_enabled && enabled;
                let ns_item =
                    make_menu_item(mtm, label, effective, Some(checked), shortcut, target_obj, *tag);
                *tag += 1;
                menu.addItem(&ns_item);
            }
            ResolvedTrayItem::Submenu { label, enabled, items: children } => {
                let effective = ancestors_enabled && enabled;
                let title = NSString::from_str(label);
                let submenu = NSMenu::new(mtm);
                submenu.setTitle(&title);
                if depth < MAX_SUBMENU_DEPTH {
                    add_menu_items(mtm, &submenu, children, depth + 1, effective, target_obj, tag);
                } else {
                    submenu.setAutoenablesItems(false);
                    crate::native_menu::set_layout_direction(&submenu);
                }
                let ns_item = NSMenuItem::new(mtm);
                ns_item.setTitle(&title);
                ns_item.setSubmenu(Some(&submenu));
                ns_item.setEnabled(effective);
                menu.addItem(&ns_item);
            }
            ResolvedTrayItem::Separator => {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            }
        }
    }
}

pub(super) fn populate_menu(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    items: &[TrayItem],
    on_event: Handler,
) -> Retained<MenuTarget> {
    let mut entries = Vec::new();
    collect_menu_entries(items, 0, true, &mut entries);
    // SAFETY: main-thread NSObject initialization immediately following set_ivars.
    let target: Retained<MenuTarget> =
        unsafe { msg_send![super(mtm.alloc().set_ivars(MenuIvars { entries, on_event })), init] };
    let target_obj: &AnyObject = &target;
    let mut tag = 0isize;
    add_menu_items(mtm, menu, items, 0, true, target_obj, &mut tag);
    target
}

pub(super) fn build_menu(
    mtm: MainThreadMarker,
    items: &[TrayItem],
    on_event: Handler,
) -> (Retained<NSMenu>, Retained<MenuTarget>) {
    let menu = NSMenu::new(mtm);
    let target = populate_menu(mtm, &menu, items, on_event);
    (menu, target)
}

fn make_menu_item(
    mtm: MainThreadMarker,
    label: &str,
    enabled: bool,
    checked: Option<bool>,
    shortcut: Option<&Shortcut>,
    target_obj: &AnyObject,
    tag: isize,
) -> Retained<NSMenuItem> {
    // SAFETY: main-thread NSMenuItem; `target` is kept alive in `ButtonTarget::last_menu` (or
    // `attached_menu`) until replaced or removed, and `clear_menu_targets` clears it before release.
    let ns_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(label),
            Some(sel!(runeTrayMenuPick:)),
            &NSString::from_str(""),
        )
    };
    // SAFETY: `target_obj` responds to `runeTrayMenuPick:`.
    unsafe { ns_item.setTarget(Some(target_obj)) };
    ns_item.setTag(tag);
    ns_item.setEnabled(enabled);
    if let Some(is_checked) = checked {
        ns_item.setState(if is_checked { 1 } else { 0 });
    }
    crate::native_menu::set_key_equivalent(&ns_item, shortcut);
    ns_item
}

/// Iteratively clears `target` and `action` on every item in `root` and all nested submenus,
/// guarding against cycles via visited pointer identity.
pub(super) fn clear_menu_targets(root: &NSMenu) {
    let mut stack = vec![Retained::from(root)];
    let mut visited: HashSet<*const NSMenu> = HashSet::new();
    while let Some(menu) = stack.pop() {
        if !visited.insert(Retained::as_ptr(&menu)) {
            continue;
        }
        for i in 0..menu.numberOfItems() {
            let Some(item) = menu.itemAtIndex(i) else { continue };
            if let Some(submenu) = item.submenu() {
                stack.push(submenu);
            }
            // SAFETY: main-thread menu item; clearing target/action prevents sends after release.
            unsafe {
                item.setTarget(None);
                item.setAction(None);
            }
        }
    }
}

#[cfg(test)]
#[path = "macos_menu_tests.rs"]
mod tests;
