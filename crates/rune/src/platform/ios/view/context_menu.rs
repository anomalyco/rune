//! UIKit `UIContextMenuInteraction` (iOS 13+) host for `RuneView`.
//!
//! Attaches one `UIContextMenuInteraction` and `RuneIosContextMenuDelegate` to `RuneView`.
//! When the user long-presses or secondary-clicks an element opted in with
//! [`El::system_context_menu`](crate::El::system_context_menu), UIKit presents the native iOS
//! context menu with a lifted `UITargetedPreview` clipped to the element's rounded bounds and
//! dispatches selected `UIAction`s back into Rune's transaction pipeline.
//!
//! Elements without [`El::system_context_menu`](crate::El::system_context_menu) return `nil`
//! from `contextMenuInteraction:configurationForMenuAtLocation:`, leaving existing Rune touch
//! gestures and custom context menus untouched.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, CGRect, CGSize, Class, NSString, RcBlock, Retained, Sel,
    class, from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, sel,
};

use crate::platform::ios::context_menu::{
    self as ios_ctx, ContextMenuNode, ContextMenuRegistry, PreviewGeometry,
    UI_MENU_ELEMENT_ATTRIBUTES_DISABLED, UI_MENU_OPTIONS_DISPLAY_INLINE,
};
use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{
    add_method, lookup_protocol, opt_obj_ptr, read_nsstring_if_kind, responds_to, rune_subclass,
};

use super::{dispatch_system_context_menu_action, query_system_context_menu};

const DELEGATE_STATE_IVAR: &CStr = c"_runeContextMenuState";

struct ContextMenuDelegateState {
    slot: Arc<WakeSlot>,
    registry: RefCell<ContextMenuRegistry>,
}

fn context_menu_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosContextMenuDelegate", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UIContextMenuInteractionDelegate") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: ivar and method encodings match `UIContextMenuInteractionDelegate` ABI.
        unsafe {
            builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR, c"^v");
            add_method!(builder, sel!(contextMenuInteraction:configurationForMenuAtLocation:), c"@@:@{CGPoint=dd}", cm_configuration_for_menu => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, CGPoint) -> *mut AnyObject);
            add_method!(builder, sel!(contextMenuInteraction:previewForHighlightingMenuWithConfiguration:), c"@@:@@", cm_preview_for_highlighting => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject);
            add_method!(builder, sel!(contextMenuInteraction:previewForDismissingMenuWithConfiguration:), c"@@:@@", cm_preview_for_dismissing => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> *mut AnyObject);
            add_method!(builder, sel!(dealloc), c"v@:", cm_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
        }
    })
}

unsafe fn state_ptr(obj: &AnyObject) -> *mut ContextMenuDelegateState {
    // SAFETY: `_runeContextMenuState` was registered as `*mut c_void` on
    // `RuneIosContextMenuDelegate`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<ContextMenuDelegateState>()
}

unsafe fn set_state_ptr(obj: &AnyObject, value: *mut ContextMenuDelegateState) {
    // SAFETY: `_runeContextMenuState` was registered as `*mut c_void` on
    // `RuneIosContextMenuDelegate`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

#[inline]
fn to_cg_rect(rect: [f32; 4]) -> CGRect {
    CGRect {
        origin: CGPoint {
            x: rect[0] as CGFloat,
            y: rect[1] as CGFloat,
        },
        size: CGSize {
            width: rect[2] as CGFloat,
            height: rect[3] as CGFloat,
        },
    }
}

// ── UIMenu / UIAction construction ───────────────────────────────────────────────────────────

struct UiMenuClasses {
    menu: &'static Class,
    action: &'static Class,
    array: &'static Class,
}

impl UiMenuClasses {
    unsafe fn load() -> Option<Self> {
        let menu = lookup_class(c"UIMenu")?;
        let action = lookup_class(c"UIAction")?;
        let array = lookup_class(c"NSMutableArray")?;
        // SAFETY: checking class factory selector availability on verified UIKit classes.
        let (has_menu, has_action) = unsafe {
            let m: BOOL = msg_send![
                menu,
                respondsToSelector: sel!(menuWithTitle:image:identifier:options:children:)
            ];
            let a: BOOL = msg_send![
                action,
                respondsToSelector: sel!(actionWithTitle:image:identifier:handler:)
            ];
            (from_objc_bool(m), from_objc_bool(a))
        };
        (has_menu && has_action).then_some(Self { menu, action, array })
    }
}

unsafe fn new_mutable_array(
    array_cls: &'static Class,
    capacity: usize,
) -> Option<Retained<AnyObject>> {
    // SAFETY: `NSMutableArray` `alloc`/`initWithCapacity:` returns a +1 owned instance or nil.
    unsafe {
        let alloc: *mut AnyObject = msg_send![array_cls, alloc];
        if alloc.is_null() {
            return None;
        }
        let raw: *mut AnyObject = msg_send![alloc, initWithCapacity: capacity];
        Retained::from_retained(raw)
    }
}

unsafe fn load_sf_symbol(name: &str) -> Option<Retained<AnyObject>> {
    let img_cls = lookup_class(c"UIImage")?;
    // SAFETY: verifying selector availability on verified `UIImage` class on the main thread.
    let has_symbol: BOOL = unsafe { msg_send![img_cls, respondsToSelector: sel!(systemImageNamed:)] };
    if !from_objc_bool(has_symbol) {
        return None;
    }
    let ns_name = NSString::from_str(name);
    // SAFETY: `systemImageNamed:` returns an optional autoreleased `UIImage *`.
    unsafe {
        let raw: *mut AnyObject = msg_send![img_cls, systemImageNamed: ns_name.as_objc_ptr()];
        Retained::retain_raw(raw)
    }
}

unsafe fn make_ui_menu(
    classes: &UiMenuClasses,
    title: &str,
    options: usize,
    children: &AnyObject,
) -> Option<Retained<AnyObject>> {
    let ns_title = NSString::from_str(title);
    // SAFETY: `UIMenu` factory selector was verified in `UiMenuClasses::load`.
    unsafe {
        let raw: *mut AnyObject = msg_send![
            classes.menu,
            menuWithTitle: ns_title.as_objc_ptr(),
            image: ptr::null::<AnyObject>(),
            identifier: ptr::null::<AnyObject>(),
            options: options,
            children: ptr::from_ref(children)
        ];
        Retained::retain_raw(raw)
    }
}

unsafe fn build_menu_node(
    node: &ContextMenuNode,
    generation: u64,
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
) -> Option<Retained<AnyObject>> {
    match node {
        ContextMenuNode::Action {
            command_id,
            title,
            badge,
            symbol,
            attributes,
        } => {
            let ns_title = NSString::from_str(title);
            // SAFETY: main-thread optional SF Symbol lookup.
            let image = symbol.as_deref().and_then(|s| unsafe { load_sf_symbol(s) });
            let block_slot = Arc::clone(slot);
            let cmd_id = *command_id;
            let handler = RcBlock::new(move |_ui_action: *mut AnyObject| {
                let caught = catch_unwind(AssertUnwindSafe(|| {
                    if let Some(view) = block_slot.upgrade() {
                        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
                        unsafe { dispatch_system_context_menu_action(&view, generation, cmd_id) };
                    }
                }));
                if caught.is_err() {
                    rune_core::eprintln_lossy!("rune: RuneIosContextMenuDelegate UIAction handler panicked");
                }
            });
            // SAFETY: `UIAction` factory selector was verified in `UiMenuClasses::load`.
            let action: Option<Retained<AnyObject>> = unsafe {
                let raw: *mut AnyObject = msg_send![
                    classes.action,
                    actionWithTitle: ns_title.as_objc_ptr(),
                    image: opt_obj_ptr(image.as_deref()),
                    identifier: ptr::null::<AnyObject>(),
                    handler: handler.as_ptr()
                ];
                Retained::retain_raw(raw)
            };
            let action = action?;
            // SAFETY: freshly created `UIAction`; attribute/state/subtitle/title setters are guarded.
            unsafe {
                let attrs = attributes.uikit_attributes();
                if attrs != 0 && responds_to(action.as_ptr(), sel!(setAttributes:)) {
                    let () = msg_send![&*action, setAttributes: attrs];
                }
                let state = attributes.uikit_state();
                if state != 0 && responds_to(action.as_ptr(), sel!(setState:)) {
                    let () = msg_send![&*action, setState: state];
                }
                if let Some(badge) = badge.as_deref() {
                    if responds_to(action.as_ptr(), sel!(setSubtitle:)) {
                        let ns_badge = NSString::from_str(badge);
                        let () = msg_send![&*action, setSubtitle: ns_badge.as_objc_ptr()];
                    } else if responds_to(action.as_ptr(), sel!(setTitle:)) {
                        let fallback =
                            crate::popup_menu::format_title_with_badge(title, Some(badge));
                        let ns_fallback = NSString::from_str(&fallback);
                        let () = msg_send![&*action, setTitle: ns_fallback.as_objc_ptr()];
                    }
                }
            }
            Some(action)
        }
        ContextMenuNode::Submenu {
            title,
            enabled,
            sections,
        } => {
            // SAFETY: main thread with verified `UiMenuClasses`.
            let children = unsafe { build_sections_array(sections, generation, slot, classes) }?;
            // SAFETY: main thread with verified `UiMenuClasses` and live `children` array.
            let menu = unsafe { make_ui_menu(classes, title, 0, &children) }?;
            if !*enabled {
                // SAFETY: guarded `setAttributes:` check for OS versions supporting disabled submenus.
                unsafe {
                    if responds_to(menu.as_ptr(), sel!(setAttributes:)) {
                        let () = msg_send![
                            &*menu,
                            setAttributes: UI_MENU_ELEMENT_ATTRIBUTES_DISABLED
                        ];
                    }
                }
            }
            Some(menu)
        }
    }
}

unsafe fn build_nodes_array(
    nodes: &[ContextMenuNode],
    generation: u64,
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
) -> Option<Retained<AnyObject>> {
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, nodes.len()) }?;
    for node in nodes {
        // SAFETY: main thread with verified `UiMenuClasses`.
        if let Some(elem) = unsafe { build_menu_node(node, generation, slot, classes) } {
            // SAFETY: `arr` is a live `NSMutableArray` and `elem` is a live `UIMenuElement`.
            let () = unsafe { msg_send![&*arr, addObject: elem.as_ptr()] };
        }
    }
    Some(arr)
}

unsafe fn build_sections_array(
    sections: &[Vec<ContextMenuNode>],
    generation: u64,
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
) -> Option<Retained<AnyObject>> {
    if sections.len() <= 1 {
        let entries = sections.first().map_or(&[][..], Vec::as_slice);
        // SAFETY: main thread with verified `UiMenuClasses`.
        return unsafe { build_nodes_array(entries, generation, slot, classes) };
    }
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, sections.len()) }?;
    for section in sections {
        // SAFETY: main thread with verified `UiMenuClasses`.
        let Some(children) = (unsafe { build_nodes_array(section, generation, slot, classes) })
        else {
            continue;
        };
        // SAFETY: main thread with verified `UiMenuClasses` and live `children`.
        if let Some(inline) =
            unsafe { make_ui_menu(classes, "", UI_MENU_OPTIONS_DISPLAY_INLINE, &children) }
        {
            // SAFETY: `arr` is a live `NSMutableArray` and `inline` is a live `UIMenu`.
            let () = unsafe { msg_send![&*arr, addObject: inline.as_ptr()] };
        }
    }
    Some(arr)
}

unsafe fn build_root_menu(
    sections: &[Vec<ContextMenuNode>],
    generation: u64,
    slot: &Arc<WakeSlot>,
) -> Option<Retained<AnyObject>> {
    // SAFETY: main-thread UIKit class/selector verification.
    let classes = unsafe { UiMenuClasses::load() }?;
    // SAFETY: main thread with verified `UiMenuClasses`.
    let children = unsafe { build_sections_array(sections, generation, slot, &classes) }?;
    // SAFETY: main thread with verified `UiMenuClasses` and live `children`.
    unsafe { make_ui_menu(&classes, "", 0, &children) }
}

// ── UITargetedPreview construction ───────────────────────────────────────────────────────────

unsafe fn build_targeted_preview(
    view: &Retained<AnyObject>,
    preview: PreviewGeometry,
) -> Option<Retained<AnyObject>> {
    // `UITargetedPreview(view:parameters:)` throws `NSInternalInconsistencyException` if `view`
    // is not attached to a `UIWindow`; guard explicitly before creating the preview.
    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
    if !unsafe { responds_to(view.as_ptr(), sel!(window)) } {
        return None;
    }
    // SAFETY: verified selector on live `RuneView`.
    let window: *mut AnyObject = unsafe { msg_send![&**view, window] };
    if window.is_null() {
        return None;
    }
    // SAFETY: `UIView.bounds` returns `CGRect` on the main thread.
    let bounds: CGRect = unsafe { msg_send![&**view, bounds] };
    let clamped = preview.clamp_to_bounds(bounds.size.width as f32, bounds.size.height as f32)?;

    let params_cls = lookup_class(c"UIPreviewParameters")?;
    let preview_cls = lookup_class(c"UITargetedPreview")?;
    // SAFETY: checking initializer selector on verified `UITargetedPreview` class.
    let has_init: BOOL = unsafe {
        msg_send![preview_cls, instancesRespondToSelector: sel!(initWithView:parameters:)]
    };
    if !from_objc_bool(has_init) {
        return None;
    }
    // SAFETY: `UIPreviewParameters` `alloc`/`init` returns a +1 owned instance or nil.
    let params: Retained<AnyObject> = unsafe {
        let alloc: *mut AnyObject = msg_send![params_cls, alloc];
        if alloc.is_null() {
            return None;
        }
        let raw: *mut AnyObject = msg_send![alloc, init];
        Retained::from_retained(raw)?
    };
    if let Some(color_cls) = lookup_class(c"UIColor") {
        // SAFETY: guarded selector checks on live `UIColor` and `UIPreviewParameters`.
        unsafe {
            let has_clear: BOOL = msg_send![color_cls, respondsToSelector: sel!(clearColor)];
            if from_objc_bool(has_clear)
                && responds_to(params.as_ptr(), sel!(setBackgroundColor:))
            {
                let clear_raw: *mut AnyObject = msg_send![color_cls, clearColor];
                if let Some(clear) = Retained::retain_raw(clear_raw) {
                    let () = msg_send![&*params, setBackgroundColor: clear.as_ptr()];
                }
            }
        }
    }
    if let Some(path_cls) = lookup_class(c"UIBezierPath") {
        // SAFETY: guarded selector checks on live `UIBezierPath` and `UIPreviewParameters`.
        unsafe {
            let has_rr: BOOL = msg_send![
                path_cls,
                respondsToSelector: sel!(bezierPathWithRoundedRect:cornerRadius:)
            ];
            if from_objc_bool(has_rr) && responds_to(params.as_ptr(), sel!(setVisiblePath:)) {
                let bezier_raw: *mut AnyObject = msg_send![
                    path_cls,
                    bezierPathWithRoundedRect: to_cg_rect(clamped.rect),
                    cornerRadius: clamped.corner_radius as CGFloat
                ];
                if let Some(bezier) = Retained::retain_raw(bezier_raw) {
                    let () = msg_send![&*params, setVisiblePath: bezier.as_ptr()];
                }
            }
        }
    }
    // SAFETY: `view` is attached to a live `UIWindow` and `params` is a valid `UIPreviewParameters`.
    unsafe {
        let alloc: *mut AnyObject = msg_send![preview_cls, alloc];
        if alloc.is_null() {
            return None;
        }
        let raw: *mut AnyObject =
            msg_send![alloc, initWithView: view.as_ptr(), parameters: params.as_ptr()];
        Retained::from_retained(raw)
    }
}

// ── UIContextMenuInteractionDelegate callbacks ───────────────────────────────────────────────

extern "C-unwind" fn cm_configuration_for_menu(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    location: CGPoint,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: UIKit invokes delegate callbacks on the main thread with a live `this`.
        unsafe { cm_configuration_for_menu_inner(this, location) }
    }))
    .unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneIosContextMenuDelegate configurationForMenuAtLocation: panicked");
        ptr::null_mut()
    })
}

unsafe fn cm_configuration_for_menu_inner(
    this: *mut AnyObject,
    location: CGPoint,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    // Retain `this` across `query_system_context_menu` so a reentrant teardown cannot free
    // `ContextMenuDelegateState` before this callback returns.
    // SAFETY: UIKit invokes `UIContextMenuInteractionDelegate` on the main thread with a live object.
    let Some(_keep_delegate) = (unsafe { Retained::retain_raw(this) }) else {
        return ptr::null_mut();
    };
    // SAFETY: `this` is strongly retained by `_keep_delegate` on the main thread.
    let ptr = unsafe { state_ptr(&*this) };
    if ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `ptr` stays valid for the lifetime of `_keep_delegate`.
    let state = unsafe { &*ptr };
    let Some(view) = state.slot.upgrade() else {
        return ptr::null_mut();
    };
    // SAFETY: `view` is strongly retained on the main thread; `query_system_context_menu` guards
    // reentrancy through `EventPump`.
    let Some(target) =
        (unsafe { query_system_context_menu(&view, location.x as f32, location.y as f32) })
    else {
        return ptr::null_mut();
    };
    if !state.slot.is_alive() {
        return ptr::null_mut();
    }
    let Some(plan) = ios_ctx::plan_context_menu(&target) else {
        return ptr::null_mut();
    };
    let Some(cfg_cls) = lookup_class(c"UIContextMenuConfiguration") else {
        return ptr::null_mut();
    };
    // SAFETY: checking class factory selector availability on `UIContextMenuConfiguration`.
    let has_factory: BOOL = unsafe {
        msg_send![
            cfg_cls,
            respondsToSelector: sel!(configurationWithIdentifier:previewProvider:actionProvider:)
        ]
    };
    if !from_objc_bool(has_factory) {
        return ptr::null_mut();
    }
    let sections = plan.sections.clone();
    let (generation, ident_str) = {
        let Ok(mut reg) = state.registry.try_borrow_mut() else {
            return ptr::null_mut();
        };
        reg.begin(plan)
    };
    let ns_ident = NSString::from_str(&ident_str);
    let action_slot = Arc::clone(&state.slot);
    let action_provider = RcBlock::new(move |_suggested: *mut AnyObject| -> *mut AnyObject {
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: UIKit invokes `actionProvider` on the main thread when building the menu.
            let menu = unsafe { build_root_menu(&sections, generation, &action_slot) };
            menu.map_or(ptr::null_mut(), Retained::autorelease)
        }))
        .unwrap_or_else(|_| {
            rune_core::eprintln_lossy!("rune: RuneIosContextMenuDelegate actionProvider panicked");
            ptr::null_mut()
        })
    });
    // SAFETY: main-thread call to verified `UIContextMenuConfiguration` factory.
    let config: Option<Retained<AnyObject>> = unsafe {
        let raw: *mut AnyObject = msg_send![
            cfg_cls,
            configurationWithIdentifier: ns_ident.as_objc_ptr(),
            previewProvider: ptr::null::<AnyObject>(),
            actionProvider: action_provider.as_ptr()
        ];
        Retained::retain_raw(raw)
    };
    config.map_or(ptr::null_mut(), Retained::autorelease)
}

unsafe fn cm_preview_for_config(
    this: *mut AnyObject,
    configuration: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() || configuration.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: UIKit invokes delegate preview callbacks on the main thread with live objects.
    let ptr = unsafe { state_ptr(&*this) };
    if ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `this` is live for the duration of this delegate callback.
    let state = unsafe { &*ptr };
    let Some(view) = state.slot.upgrade() else {
        return ptr::null_mut();
    };
    // SAFETY: guarded selector check on live `UIContextMenuConfiguration`.
    if !unsafe { responds_to(configuration, sel!(identifier)) } {
        return ptr::null_mut();
    }
    // SAFETY: verified selector on live `UIContextMenuConfiguration`.
    let ident: *mut AnyObject = unsafe { msg_send![configuration, identifier] };
    // SAFETY: `identifier` is nil or a live `id<NSCopying>` retained by `configuration`.
    let Some(ident_str) = (unsafe { ident.as_ref().and_then(|obj| read_nsstring_if_kind(obj)) })
    else {
        return ptr::null_mut();
    };
    let preview = {
        let Ok(reg) = state.registry.try_borrow() else {
            return ptr::null_mut();
        };
        reg.preview_for(&ident_str)
    };
    let Some(preview) = preview else {
        return ptr::null_mut();
    };
    // SAFETY: main-thread `UITargetedPreview` construction on live `RuneView`.
    let targeted = unsafe { build_targeted_preview(&view, preview) };
    targeted.map_or(ptr::null_mut(), Retained::autorelease)
}

extern "C-unwind" fn cm_preview_for_highlighting(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    configuration: *mut AnyObject,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: main-thread UIKit delegate callback with live objects.
        unsafe { cm_preview_for_config(this, configuration) }
    }))
    .unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneIosContextMenuDelegate previewForHighlighting panicked");
        ptr::null_mut()
    })
}

extern "C-unwind" fn cm_preview_for_dismissing(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    configuration: *mut AnyObject,
) -> *mut AnyObject {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: main-thread UIKit delegate callback with live objects.
        unsafe { cm_preview_for_config(this, configuration) }
    }))
    .unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneIosContextMenuDelegate previewForDismissing panicked");
        ptr::null_mut()
    })
}

extern "C-unwind" fn cm_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let state_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` runs once before superclass teardown.
        unsafe {
            let ptr = state_ptr(&*this);
            if !ptr.is_null() {
                set_state_ptr(&*this, ptr::null_mut());
                drop(Box::from_raw(ptr));
            }
        }
    }));
    if state_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosContextMenuDelegate dealloc state drop panicked");
    }
    let super_caught = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `dealloc` finishes with superclass teardown.
        unsafe {
            let () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }));
    if super_caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneIosContextMenuDelegate super dealloc panicked");
    }
}

// ── Host lifecycle ───────────────────────────────────────────────────────────────────────────

/// Owns `RuneView`'s `UIContextMenuInteraction` and delegate outside `cell.inner`.
#[derive(Default)]
pub(super) struct ContextMenuHost {
    interaction: Option<Retained<AnyObject>>,
    delegate: Option<Retained<AnyObject>>,
}

impl ContextMenuHost {
    /// Attaches a `UIContextMenuInteraction` (iOS 13+) to `view` when supported by UIKit.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread with a live `RuneView`.
    pub(super) unsafe fn attach(view: &AnyObject, slot: Arc<WakeSlot>) -> Self {
        let Some(cls) = lookup_class(c"UIContextMenuInteraction") else {
            return Self::default();
        };
        // SAFETY: checking selector availability on live `RuneView`.
        if !unsafe { responds_to(ptr::from_ref(view), sel!(addInteraction:)) } {
            return Self::default();
        }
        let del_cls = context_menu_delegate_class();
        // SAFETY: `RuneIosContextMenuDelegate` inherits `NSObject.new`, returning +1 instance.
        let raw_del: *mut AnyObject = unsafe { msg_send![del_cls, new] };
        // SAFETY: `raw_del` is a freshly allocated +1 `RuneIosContextMenuDelegate` or nil.
        let Some(delegate) = (unsafe { Retained::from_retained(raw_del) }) else {
            return Self::default();
        };
        let state = Box::into_raw(Box::new(ContextMenuDelegateState {
            slot,
            registry: RefCell::new(ContextMenuRegistry::default()),
        }));
        // SAFETY: `delegate` is a freshly allocated `RuneIosContextMenuDelegate`.
        unsafe { set_state_ptr(&delegate, state) };
        // SAFETY: `UIContextMenuInteraction.alloc.initWithDelegate:` returns a +1 instance.
        let interaction: Option<Retained<AnyObject>> = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            if alloc.is_null() {
                None
            } else {
                let raw: *mut AnyObject = msg_send![alloc, initWithDelegate: delegate.as_ptr()];
                Retained::from_retained(raw)
            }
        };
        let Some(interaction) = interaction else {
            return Self::default();
        };
        // SAFETY: `view` supports `addInteraction:` and `interaction` is live on the main thread.
        let () = unsafe { msg_send![view, addInteraction: interaction.as_ptr()] };
        Self {
            interaction: Some(interaction),
            delegate: Some(delegate),
        }
    }
}

/// Resolves a `UIAction`'s `(generation, command_id)` through the attached delegate's
/// generation-guarded registry before borrowing `cell.inner`.
///
/// # Safety
/// Must be called on UIKit's main thread.
pub(super) unsafe fn resolve_action(
    host_cell: &RefCell<ContextMenuHost>,
    generation: u64,
    command_id: u32,
) -> Option<(String, String)> {
    let host = host_cell.try_borrow().ok()?;
    let delegate = host.delegate.as_ref()?;
    // SAFETY: `delegate` is strongly retained by `host` on the main thread.
    let ptr = unsafe { state_ptr(&**delegate) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` lives as long as `delegate`.
    let mut reg = unsafe { (*ptr).registry.try_borrow_mut().ok()? };
    reg.resolve_action(generation, command_id)
}

/// Invalidates active menu sessions and removes `UIContextMenuInteraction` from `view` on
/// teardown AFTER `cell.inner` has been released.
///
/// # Safety
/// Must be called on UIKit's main thread with a live `RuneView` and unborrowed `cell.inner`.
pub(super) unsafe fn teardown(host_cell: &RefCell<ContextMenuHost>, view: &AnyObject) {
    let detached = {
        let Ok(mut host) = host_cell.try_borrow_mut() else {
            return;
        };
        (host.interaction.take(), host.delegate.take())
    };
    let (interaction, delegate) = detached;
    if let Some(ref del) = delegate {
        // SAFETY: `del` is live on the main thread; clear registry so pending actions cannot fire.
        let ptr = unsafe { state_ptr(&**del) };
        if !ptr.is_null()
            && let Ok(mut reg) = unsafe { (*ptr).registry.try_borrow_mut() }
        {
            reg.clear();
        }
    }
    if let Some(interaction) = interaction {
        // SAFETY: guarded selector check on live `RuneView`.
        unsafe {
            if responds_to(ptr::from_ref(view), sel!(removeInteraction:)) {
                let () = msg_send![view, removeInteraction: interaction.as_ptr()];
            }
        }
    }
    drop(delegate);
}