use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, CGRect, CGSize, Class, NSString, RcBlock, Retained, Sel,
    YES, class, from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, sel,
};

use crate::Label;
use crate::labels::label;
use crate::platform::ios::context_menu::{
    UI_MENU_ELEMENT_ATTRIBUTES_DISABLED, UI_MENU_OPTIONS_DISPLAY_INLINE,
};
use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::edit_actions::EditAction;
use crate::platform::ios::host::objc::{
    add_method, lookup_protocol, opt_obj_ptr, responds_to, rune_subclass,
};
use crate::platform::ios::view::{
    handle_edit_menu_dismissed, handle_edit_menu_pick, handle_edit_menu_popup_pick,
    query_writing_tools_enabled,
};

use super::suggested::{
    append_menu_elements, collect_writing_tools_actions, find_suggested_paste_command,
};
use super::{
    EditMenuActions, EditMenuContent, EditMenuNode, standard_menu_allows_writing_tools,
};

const DELEGATE_STATE_IVAR: &CStr = c"_runeEditMenuState";
/// `UIEditMenuArrowDirectionDown` (`2`): points downward so the menu prefers appearing above the selection.
const UI_EDIT_MENU_ARROW_DIRECTION_DOWN: isize = 2;

struct DelegateState {
    slot: Arc<WakeSlot>,
    content: RefCell<EditMenuContent>,
    target_rect: Cell<[f32; 4]>,
}

struct UiMenuClasses {
    menu: &'static Class,
    action: &'static Class,
    cmd: Option<&'static Class>,
    array: &'static Class,
}

impl UiMenuClasses {
    unsafe fn load() -> Option<Self> {
        let menu = lookup_class(c"UIMenu")?;
        let action = lookup_class(c"UIAction")?;
        let array = lookup_class(c"NSMutableArray")?;
        // SAFETY: checking class selector availability on verified UIKit classes on main thread.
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
        if !has_menu || !has_action {
            return None;
        }
        let cmd = lookup_class(c"UICommand").filter(|&cls| {
            // SAFETY: checking class selector availability on verified `UICommand` class.
            let ok: BOOL = unsafe {
                msg_send![cls, respondsToSelector: sel!(commandWithTitle:image:action:propertyList:)]
            };
            from_objc_bool(ok)
        });
        Some(Self { menu, action, cmd, array })
    }
}

fn edit_menu_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneEditMenuDelegate", c"NSObject", |builder| {
        if let Some(proto) = lookup_protocol(c"UIEditMenuInteractionDelegate") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: ivar and method signatures match `UIEditMenuInteractionDelegate` ABI contracts.
        unsafe {
            builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR, c"^v");
            add_method!(
                builder,
                sel!(editMenuInteraction:menuForConfiguration:suggestedActions:),
                c"@@:@@@",
                em_menu_for_config => extern "C-unwind" fn(
                    *mut AnyObject,
                    Sel,
                    *mut AnyObject,
                    *mut AnyObject,
                    *mut AnyObject,
                ) -> *mut AnyObject
            );
            add_method!(
                builder,
                sel!(editMenuInteraction:targetRectForConfiguration:),
                c"{CGRect={CGPoint=dd}{CGSize=dd}}@:@@",
                em_target_rect_for_config => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> CGRect
            );
            add_method!(
                builder,
                sel!(editMenuInteraction:willDismissMenuForConfiguration:animator:),
                c"v@:@@@",
                em_will_dismiss => extern "C-unwind" fn(
                    *mut AnyObject,
                    Sel,
                    *mut AnyObject,
                    *mut AnyObject,
                    *mut AnyObject,
                )
            );
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                em_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

unsafe fn state_ptr(obj: &AnyObject) -> *mut DelegateState {
    // SAFETY: `_runeEditMenuState` was registered as `*mut c_void` on `RuneEditMenuDelegate`.
    let Some(slot) =
        (unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) })
    else {
        return ptr::null_mut();
    };
    // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
    unsafe { slot.read() }.cast::<DelegateState>()
}

unsafe fn set_state_ptr(obj: &AnyObject, value: *mut DelegateState) {
    // SAFETY: `_runeEditMenuState` was registered as `*mut c_void` on `RuneEditMenuDelegate`.
    if let Some(slot) =
        unsafe { ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR) }
    {
        // SAFETY: `slot` points to the `*mut c_void` ivar.
        unsafe { slot.write(value.cast::<c_void>()) };
    }
}

fn action_title(action: EditAction) -> String {
    match action {
        EditAction::Cut => label(Label::Cut),
        EditAction::Copy => label(Label::Copy),
        EditAction::Paste => label(Label::Paste),
        EditAction::SelectAll => label(Label::SelectAll),
        EditAction::Undo => "Undo".to_owned(),
        EditAction::Redo => "Redo".to_owned(),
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
    let has_symbol: BOOL =
        unsafe { msg_send![img_cls, respondsToSelector: sel!(systemImageNamed:)] };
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

unsafe fn make_paste_command(
    classes: &UiMenuClasses,
    title: &NSString,
    image: Option<&AnyObject>,
    suggested_paste: Option<&Retained<AnyObject>>,
) -> Option<Retained<AnyObject>> {
    if let Some(cmd) = suggested_paste {
        return Some(Retained::clone(cmd));
    }
    let cmd_cls = classes.cmd?;
    // SAFETY: `UICommand` class and factory selector verified in `UiMenuClasses::load`;
    // returns a `+0` autoreleased `UICommand *` or nil.
    unsafe {
        let raw: *mut AnyObject = msg_send![
            cmd_cls,
            commandWithTitle: title.as_objc_ptr(),
            image: opt_obj_ptr(image),
            action: sel!(paste:),
            propertyList: ptr::null::<AnyObject>()
        ];
        Retained::retain_raw(raw)
    }
}

unsafe fn build_standard_menu(
    actions: EditMenuActions,
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
    suggested_paste: Option<&Retained<AnyObject>>,
    extra_elements: &[Retained<AnyObject>],
) -> Option<Retained<AnyObject>> {
    let list = actions.ordered_actions();
    if list.is_empty() {
        return None;
    }
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, list.len() + extra_elements.len()) }?;
    for act in list {
        let title = NSString::from_str(&action_title(act));
        if act == EditAction::Paste
            && let Some(cmd) = unsafe { make_paste_command(classes, &title, None, suggested_paste) }
        {
            // SAFETY: `arr` is a live `NSMutableArray` and `cmd` is a live `UIMenuElement`.
            let _: () = unsafe { msg_send![&*arr, addObject: cmd.as_ptr()] };
            continue;
        }
        let block_slot = Arc::clone(slot);
        let block = RcBlock::new(move |_ui_action: *mut AnyObject| {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                if let Some(view) = block_slot.upgrade() {
                    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
                    unsafe { handle_edit_menu_pick(&view, act) };
                }
            }));
            if caught.is_err() {
                rune_core::eprintln_lossy!("rune: RuneEditMenuDelegate standard UIAction handler panicked");
            }
        });
        // SAFETY: `UIAction` factory selector was verified in `UiMenuClasses::load`.
        let ui_act: Option<Retained<AnyObject>> = unsafe {
            let raw: *mut AnyObject = msg_send![
                classes.action,
                actionWithTitle: title.as_objc_ptr(),
                image: ptr::null::<AnyObject>(),
                identifier: ptr::null::<AnyObject>(),
                handler: block.as_ptr()
            ];
            Retained::retain_raw(raw)
        };
        if let Some(ui_act) = ui_act {
            // SAFETY: `arr` is a live `NSMutableArray` and `ui_act` is a live `UIAction`.
            let _: () = unsafe { msg_send![&*arr, addObject: ui_act.as_ptr()] };
        }
    }
    // SAFETY: `arr` is a live `NSMutableArray` and `extra_elements` are live `UIMenuElement`s.
    unsafe { append_menu_elements(&arr, extra_elements) };
    // SAFETY: `UIMenu` factory selector was verified in `UiMenuClasses::load`.
    unsafe { make_ui_menu(classes, "", 0, &arr) }
}

unsafe fn build_popup_node(
    node: &EditMenuNode,
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
    suggested_paste: Option<&Retained<AnyObject>>,
) -> Option<Retained<AnyObject>> {
    match node {
        EditMenuNode::Action {
            id,
            title,
            symbol,
            attributes,
        } => {
            let ns_title = NSString::from_str(title);
            // SAFETY: main-thread optional SF Symbol lookup.
            let image = symbol.as_deref().and_then(|s| unsafe { load_sf_symbol(s) });
            if id == "paste"
                && attributes.enabled
                && let Some(cmd) = unsafe {
                    make_paste_command(classes, &ns_title, image.as_deref(), suggested_paste)
                }
            {
                return Some(cmd);
            }
            let block_slot = Arc::clone(slot);
            let item_id = id.clone();
            let handler = RcBlock::new(move |_ui_action: *mut AnyObject| {
                let caught = catch_unwind(AssertUnwindSafe(|| {
                    if let Some(view) = block_slot.upgrade() {
                        // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
                        unsafe { handle_edit_menu_popup_pick(&view, item_id.clone()) };
                    }
                }));
                if caught.is_err() {
                    rune_core::eprintln_lossy!("rune: RuneEditMenuDelegate popup UIAction handler panicked");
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
            // SAFETY: freshly created `UIAction`; attribute/state setters are selector-guarded.
            unsafe {
                let attrs = attributes.uikit_attributes();
                if attrs != 0 && responds_to(action.as_ptr(), sel!(setAttributes:)) {
                    let () = msg_send![&*action, setAttributes: attrs];
                }
                let state = attributes.uikit_state();
                if state != 0 && responds_to(action.as_ptr(), sel!(setState:)) {
                    let () = msg_send![&*action, setState: state];
                }
            }
            Some(action)
        }
        EditMenuNode::Submenu {
            title,
            enabled,
            sections,
        } => {
            // SAFETY: main thread with verified `UiMenuClasses`.
            let children =
                unsafe { build_popup_sections(sections, slot, classes, suggested_paste) }?;
            // SAFETY: main thread with verified `UiMenuClasses` and live `children` array.
            let menu = unsafe { make_ui_menu(classes, title, 0, &children) }?;
            if !*enabled {
                // SAFETY: selector-guarded `setAttributes:` on freshly created `UIMenu`.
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

unsafe fn build_popup_nodes(
    nodes: &[EditMenuNode],
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
    suggested_paste: Option<&Retained<AnyObject>>,
) -> Option<Retained<AnyObject>> {
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, nodes.len()) }?;
    for node in nodes {
        // SAFETY: main thread with verified `UiMenuClasses`.
        if let Some(elem) = unsafe { build_popup_node(node, slot, classes, suggested_paste) } {
            // SAFETY: `arr` is a live `NSMutableArray` and `elem` is a live `UIMenuElement`.
            let () = unsafe { msg_send![&*arr, addObject: elem.as_ptr()] };
        }
    }
    Some(arr)
}

unsafe fn build_popup_sections(
    sections: &[Vec<EditMenuNode>],
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
    suggested_paste: Option<&Retained<AnyObject>>,
) -> Option<Retained<AnyObject>> {
    if sections.len() <= 1 {
        let entries = sections.first().map_or(&[][..], Vec::as_slice);
        // SAFETY: main thread with verified `UiMenuClasses`.
        return unsafe { build_popup_nodes(entries, slot, classes, suggested_paste) };
    }
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, sections.len()) }?;
    for section in sections {
        // SAFETY: main thread with verified `UiMenuClasses`.
        let Some(children) = (unsafe { build_popup_nodes(section, slot, classes, suggested_paste) })
        else {
            continue;
        };
        // SAFETY: main thread with verified `UiMenuClasses` and live `children` array.
        if let Some(inline) =
            unsafe { make_ui_menu(classes, "", UI_MENU_OPTIONS_DISPLAY_INLINE, &children) }
        {
            // SAFETY: `arr` is a live `NSMutableArray` and `inline` is a live `UIMenu`.
            let () = unsafe { msg_send![&*arr, addObject: inline.as_ptr()] };
        }
    }
    Some(arr)
}

extern "C-unwind" fn em_menu_for_config(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _config: *mut AnyObject,
    suggested: *mut AnyObject,
) -> *mut AnyObject {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `this` is a non-null `RuneEditMenuDelegate` passed by UIKit on the main thread.
        let ptr = unsafe { state_ptr(&*this) };
        if ptr.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `ptr` was allocated by `ensure_interaction` and lives until `em_dealloc`.
        let state = unsafe { &*ptr };
        let Ok(content) = state.content.try_borrow().map(|c| c.clone()) else {
            return ptr::null_mut();
        };
        if content.is_empty() {
            return ptr::null_mut();
        }
        // SAFETY: main-thread UIKit class/selector verification.
        let Some(classes) = (unsafe { UiMenuClasses::load() }) else {
            return ptr::null_mut();
        };
        // SAFETY: `suggested` is null or UIKit's live `NSArray<UIMenuElement *> *` on main thread.
        let suggested_paste = unsafe { find_suggested_paste_command(suggested, 0) };
        let allow_wt = state.slot.upgrade().is_some_and(|view| {
            // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
            unsafe { query_writing_tools_enabled(&view) }
        });
        let suggested_wt = if allow_wt {
            // SAFETY: `suggested` is null or UIKit's live `NSArray<UIMenuElement *> *` on main thread.
            unsafe { collect_writing_tools_actions(suggested) }
        } else {
            Vec::new()
        };
        let menu = match content {
            EditMenuContent::Standard(actions) => {
                let extra = if standard_menu_allows_writing_tools(actions, allow_wt) {
                    suggested_wt.as_slice()
                } else {
                    &[]
                };
                // SAFETY: main thread with verified `UiMenuClasses`.
                unsafe {
                    build_standard_menu(
                        actions,
                        &state.slot,
                        &classes,
                        suggested_paste.as_ref(),
                        extra,
                    )
                }
            }
            EditMenuContent::Popup(plan) => {
                // SAFETY: main thread with verified `UiMenuClasses`.
                unsafe {
                    build_popup_sections(
                        &plan.sections,
                        &state.slot,
                        &classes,
                        suggested_paste.as_ref(),
                    )
                    .and_then(|children| {
                        if !suggested_wt.is_empty() && plan.sections.len() > 1
                            && let Some(wt_arr) = new_mutable_array(classes.array, suggested_wt.len())
                        {
                            append_menu_elements(&wt_arr, &suggested_wt);
                            if let Some(inline) = make_ui_menu(&classes, "", UI_MENU_OPTIONS_DISPLAY_INLINE, &wt_arr) {
                                let (): () = msg_send![&*children, addObject: inline.as_ptr()];
                            }
                        } else if !suggested_wt.is_empty() {
                            append_menu_elements(&children, &suggested_wt);
                        }
                        make_ui_menu(&classes, "", 0, &children)
                    })
                }
            }
        };
        menu.map_or(ptr::null_mut(), Retained::autorelease)
    }));
    match caught {
        Ok(menu) => menu,
        Err(_) => {
            rune_core::eprintln_lossy!("rune: RuneEditMenuDelegate menuForConfiguration panicked");
            ptr::null_mut()
        }
    }
}

#[inline]
fn to_cg_rect(rect: [f32; 4]) -> CGRect {
    CGRect {
        origin: CGPoint { x: rect[0] as CGFloat, y: rect[1] as CGFloat },
        size: CGSize { width: rect[2].max(2.0) as CGFloat, height: rect[3].max(18.0) as CGFloat },
    }
}

unsafe fn show_legacy_menu(view: &AnyObject, target_rect: [f32; 4]) {
    if let Some(mc_cls) = lookup_class(c"UIMenuController") {
        // SAFETY: `UIMenuController.sharedMenuController` and `showMenuFromView:rect:` are
        // main-thread UIKit methods.
        let shared: *mut AnyObject = unsafe { msg_send![mc_cls, sharedMenuController] };
        if !shared.is_null() {
            // SAFETY: `shared` is non-null `UIMenuController` and `view` is a live `UIView`.
            let _: () = unsafe {
                msg_send![
                    shared,
                    showMenuFromView: ptr::from_ref(view),
                    rect: to_cg_rect(target_rect)
                ]
            };
        }
    }
}

extern "C-unwind" fn em_target_rect_for_config(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _config: *mut AnyObject,
) -> CGRect {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        let rect = if !this.is_null() {
            // SAFETY: `this` is a non-null `RuneEditMenuDelegate` on the main thread.
            let ptr = unsafe { state_ptr(&*this) };
            if !ptr.is_null() {
                // SAFETY: `ptr` lives until `em_dealloc` on the main thread.
                unsafe { (*ptr).target_rect.get() }
            } else {
                [0.0, 0.0, 2.0, 18.0]
            }
        } else {
            [0.0, 0.0, 2.0, 18.0]
        };
        to_cg_rect(rect)
    }));
    caught.unwrap_or_else(|_| {
        rune_core::eprintln_lossy!("rune: RuneEditMenuDelegate targetRectForConfiguration panicked");
        to_cg_rect([0.0, 0.0, 2.0, 18.0])
    })
}

extern "C-unwind" fn em_will_dismiss(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _config: *mut AnyObject,
    _animator: *mut AnyObject,
) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() {
            return;
        }
        // SAFETY: `this` is a non-null `RuneEditMenuDelegate` on the main thread.
        let ptr = unsafe { state_ptr(&*this) };
        if ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` lives until `em_dealloc` on the main thread.
        let slot = Arc::clone(unsafe { &(*ptr).slot });
        if let Some(view) = slot.upgrade() {
            // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
            unsafe { handle_edit_menu_dismissed(&view) };
        }
    }));
    if caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneEditMenuDelegate willDismissMenuForConfiguration panicked");
    }
}

extern "C-unwind" fn em_dealloc(this: *mut AnyObject, _cmd: Sel) {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() {
            return;
        }
        // SAFETY: `dealloc` owns exclusive teardown of `this` and its boxed `DelegateState`.
        unsafe {
            let ptr = state_ptr(&*this);
            if !ptr.is_null() {
                set_state_ptr(&*this, ptr::null_mut());
                let _ = Box::from_raw(ptr);
            }
            let _: () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }));
    if caught.is_err() {
        rune_core::eprintln_lossy!("rune: RuneEditMenuDelegate dealloc panicked");
    }
}

/// Owns the attached `UIEditMenuInteraction` (iOS 16+) and its delegate outside `cell.inner`
/// so UIKit callbacks never double-borrow `ViewCell`.
#[derive(Default)]
pub(in crate::platform::ios) struct EditMenuHost {
    interaction: Option<Retained<AnyObject>>,
    delegate: Option<Retained<AnyObject>>,
}

impl EditMenuHost {
    unsafe fn ensure_interaction(
        &mut self,
        view: &AnyObject,
        slot: &Arc<WakeSlot>,
    ) -> Option<(&Retained<AnyObject>, &Retained<AnyObject>)> {
        if self.interaction.is_none() {
            let interaction_cls = lookup_class(c"UIEditMenuInteraction")?;
            let del_cls = edit_menu_delegate_class();
            // SAFETY: `RuneEditMenuDelegate` inherits `NSObject.new`, returning +1 owned or nil.
            let raw_del: *mut AnyObject = unsafe { msg_send![del_cls, new] };
            // SAFETY: `raw_del` is a +1 owned instance from `new`.
            let del = unsafe { Retained::from_retained(raw_del)? };
            let state = Box::into_raw(Box::new(DelegateState {
                slot: Arc::clone(slot),
                content: RefCell::new(EditMenuContent::default()),
                target_rect: Cell::new([0.0, 0.0, 2.0, 18.0]),
            }));
            // SAFETY: `del` is a live `RuneEditMenuDelegate`; `state` is freed in `em_dealloc`.
            unsafe {
                set_state_ptr(&del, state);
            }
            // SAFETY: `UIEditMenuInteraction.alloc.initWithDelegate:` returns +1 owned or nil.
            let alloc: *mut AnyObject = unsafe { msg_send![interaction_cls, alloc] };
            if alloc.is_null() {
                return None;
            }
            // SAFETY: `alloc` is non-null and `del` conforms to `UIEditMenuInteractionDelegate`.
            let raw_int: *mut AnyObject =
                unsafe { msg_send![alloc, initWithDelegate: del.as_ptr()] };
            // SAFETY: `raw_int` is a +1 owned instance from `initWithDelegate:`.
            let interaction = unsafe { Retained::from_retained(raw_int)? };
            // SAFETY: `view` is a live `UIView` and `interaction` is a live `UIEditMenuInteraction`.
            let _: () = unsafe { msg_send![view, addInteraction: interaction.as_ptr()] };
            self.delegate = Some(del);
            self.interaction = Some(interaction);
        }
        Some((self.interaction.as_ref()?, self.delegate.as_ref()?))
    }

    /// Presents the native edit menu anchored at `(target_rect, source_point)`.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread after releasing `cell.inner`.
    pub(in crate::platform::ios) unsafe fn present(
        &mut self,
        view: &AnyObject,
        slot: &Arc<WakeSlot>,
        target_rect: [f32; 4],
        source_point: (f32, f32),
        content: EditMenuContent,
    ) {
        // SAFETY: caller guarantees main thread and live `view`.
        if let Some((interaction, del)) = unsafe { self.ensure_interaction(view, slot) } {
            // SAFETY: `del` is a live `RuneEditMenuDelegate`.
            let ptr = unsafe { state_ptr(&**del) };
            if !ptr.is_null() {
                // SAFETY: `ptr` lives until `em_dealloc` on the main thread.
                unsafe {
                    if let Ok(mut slot_content) = (*ptr).content.try_borrow_mut() {
                        *slot_content = content;
                    }
                    (*ptr).target_rect.set(target_rect);
                }
            }
            if let Some(cfg_cls) = lookup_class(c"UIEditMenuConfiguration") {
                let pt = CGPoint {
                    x: source_point.0 as CGFloat,
                    y: source_point.1 as CGFloat,
                };
                // SAFETY: `UIEditMenuConfiguration` factory selector on verified class.
                let cfg: Option<Retained<AnyObject>> = unsafe {
                    let raw: *mut AnyObject = msg_send![
                        cfg_cls,
                        configurationWithIdentifier: ptr::null::<AnyObject>(),
                        sourcePoint: pt
                    ];
                    Retained::retain_raw(raw)
                };
                if let Some(cfg) = cfg {
                    // SAFETY: `interaction` and `cfg` are live UIKit objects on the main thread;
                    // `setPreferredArrowDirection:` is selector-guarded and takes `NSInteger`.
                    unsafe {
                        if responds_to(cfg.as_ptr(), sel!(setPreferredArrowDirection:)) {
                            let _: () = msg_send![&*cfg, setPreferredArrowDirection: UI_EDIT_MENU_ARROW_DIRECTION_DOWN];
                        }
                        let _: () = msg_send![&**interaction, presentEditMenuWithConfiguration: cfg.as_ptr()];
                    }
                }
            }
            return;
        }

        // iOS 15 fallback: `UIMenuController` drives `RuneView`'s `canPerformAction:withSender:`.
        // SAFETY: caller guarantees main thread and live `view`.
        unsafe { show_legacy_menu(view, target_rect) };
    }

    /// Updates the visible menu position without tearing it down.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread after releasing `cell.inner`.
    pub(in crate::platform::ios) unsafe fn update_position(
        &mut self,
        view: &AnyObject,
        target_rect: [f32; 4],
        content: EditMenuContent,
    ) {
        if let (Some(interaction), Some(del)) =
            (self.interaction.as_ref(), self.delegate.as_ref())
        {
            // SAFETY: `del` is a live `RuneEditMenuDelegate`.
            let ptr = unsafe { state_ptr(&**del) };
            if !ptr.is_null() {
                // SAFETY: `ptr` lives until `em_dealloc` on the main thread.
                unsafe {
                    if let Ok(mut slot_content) = (*ptr).content.try_borrow_mut() {
                        *slot_content = content;
                    }
                    (*ptr).target_rect.set(target_rect);
                }
            }
            // SAFETY: `interaction` is a live `UIEditMenuInteraction` on the main thread.
            let _: () =
                unsafe { msg_send![&**interaction, updateVisibleMenuPositionAnimated: YES] };
            return;
        }
        // SAFETY: caller guarantees main thread and live `view`.
        unsafe { show_legacy_menu(view, target_rect) };
    }

    /// Dismisses the currently visible edit menu.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread after releasing `cell.inner`.
    pub(in crate::platform::ios) unsafe fn dismiss(&mut self, view: &AnyObject) {
        if let Some(interaction) = self.interaction.as_ref() {
            // SAFETY: `interaction` is a live `UIEditMenuInteraction` on the main thread.
            let _: () = unsafe { msg_send![&**interaction, dismissMenu] };
            return;
        }
        if let Some(mc_cls) = lookup_class(c"UIMenuController") {
            // SAFETY: `UIMenuController.sharedMenuController` on main thread.
            let shared: *mut AnyObject = unsafe { msg_send![mc_cls, sharedMenuController] };
            if !shared.is_null() {
                // SAFETY: `shared` is non-null and `view` is a live `UIView`.
                let _: () = unsafe { msg_send![shared, hideMenuFromView: ptr::from_ref(view)] };
            }
        }
    }

    /// Detaches the `UIEditMenuInteraction` on view teardown.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread.
    pub(in crate::platform::ios) unsafe fn teardown(&mut self, view: &AnyObject) {
        if let Some(interaction) = self.interaction.take() {
            // SAFETY: `interaction` and `view` are live on the main thread.
            let _: () = unsafe { msg_send![&*interaction, dismissMenu] };
            // SAFETY: `interaction` was added to `view` in `ensure_interaction`.
            let _: () = unsafe { msg_send![view, removeInteraction: interaction.as_ptr()] };
        }
        self.delegate = None;
    }
}