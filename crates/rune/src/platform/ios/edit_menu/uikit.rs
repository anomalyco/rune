use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use crate::Label;
use crate::labels::label;
use crate::platform::ios::context_menu::{
    UI_MENU_ELEMENT_ATTRIBUTES_DISABLED, UI_MENU_OPTIONS_DISPLAY_INLINE,
};
use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::edit_actions::EditAction;
use crate::platform::ios::view::{
    handle_edit_menu_dismissed, handle_edit_menu_pick, handle_edit_menu_popup_pick,
};

use super::{EditMenuActions, EditMenuContent, EditMenuNode};

const DELEGATE_STATE_IVAR: &CStr = c"_runeEditMenuState";

struct DelegateState {
    slot: Arc<WakeSlot>,
    content: RefCell<EditMenuContent>,
    target_rect: Cell<[f32; 4]>,
}

struct UiMenuClasses {
    menu: &'static AnyClass,
    action: &'static AnyClass,
    array: &'static AnyClass,
}

impl UiMenuClasses {
    unsafe fn load() -> Option<Self> {
        let menu = AnyClass::get(c"UIMenu")?;
        let action = AnyClass::get(c"UIAction")?;
        let array = AnyClass::get(c"NSMutableArray")?;
        // SAFETY: checking class selector availability on verified UIKit classes on main thread.
        let (has_menu, has_action) = unsafe {
            let m: bool = msg_send![
                menu,
                respondsToSelector: sel!(menuWithTitle:image:identifier:options:children:)
            ];
            let a: bool = msg_send![
                action,
                respondsToSelector: sel!(actionWithTitle:image:identifier:handler:)
            ];
            (m, a)
        };
        (has_menu && has_action).then_some(Self { menu, action, array })
    }
}

fn edit_menu_delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let Some(superclass) = AnyClass::get(c"NSObject") else {
            panic!("rune: Foundation NSObject class unavailable on iOS");
        };
        let Some(mut builder) = ClassBuilder::new(c"RuneEditMenuDelegate", superclass) else {
            return AnyClass::get(c"RuneEditMenuDelegate").unwrap_or(superclass);
        };
        builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR);
        if let Some(proto) = AnyProtocol::get(c"UIEditMenuInteractionDelegate") {
            let _ = builder.add_protocol(proto);
        }
        // SAFETY: method signatures match `UIEditMenuInteractionDelegate` ABI contracts.
        unsafe {
            builder.add_method(
                sel!(editMenuInteraction:menuForConfiguration:suggestedActions:),
                em_menu_for_config
                    as extern "C" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                        *mut AnyObject,
                    ) -> *mut AnyObject,
            );
            builder.add_method(
                sel!(editMenuInteraction:targetRectForConfiguration:),
                em_target_rect_for_config
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> CGRect,
            );
            builder.add_method(
                sel!(editMenuInteraction:willDismissMenuForConfiguration:animator:),
                em_will_dismiss
                    as extern "C" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                        *mut AnyObject,
                    ),
            );
            builder.add_method(sel!(dealloc), em_dealloc as extern "C" fn(*mut AnyObject, Sel));
        }
        builder.register()
    })
}

unsafe fn state_ptr(obj: &AnyObject) -> *mut DelegateState {
    let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) else {
        return ptr::null_mut();
    };
    // SAFETY: `_runeEditMenuState` was registered as `*mut c_void` on `RuneEditMenuDelegate`.
    let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(obj).read() };
    raw.cast::<DelegateState>()
}

unsafe fn set_state_ptr(obj: &AnyObject, ptr: *mut DelegateState) {
    if let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) {
        // SAFETY: `_runeEditMenuState` was registered as `*mut c_void` on `RuneEditMenuDelegate`.
        unsafe { ivar.load_ptr::<*mut c_void>(obj).write(ptr.cast::<c_void>()) };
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
    array_cls: &'static AnyClass,
    capacity: usize,
) -> Option<Retained<AnyObject>> {
    // SAFETY: `NSMutableArray` `alloc`/`initWithCapacity:` returns a +1 owned instance or nil.
    unsafe {
        let alloc: *mut AnyObject = msg_send![array_cls, alloc];
        if alloc.is_null() {
            return None;
        }
        let raw: *mut AnyObject = msg_send![alloc, initWithCapacity: capacity];
        Retained::from_raw(raw)
    }
}

unsafe fn load_sf_symbol(name: &str) -> Option<Retained<AnyObject>> {
    let img_cls = AnyClass::get(c"UIImage")?;
    // SAFETY: verifying selector availability on verified `UIImage` class on the main thread.
    let has_symbol: bool =
        unsafe { msg_send![img_cls, respondsToSelector: sel!(systemImageNamed:)] };
    if !has_symbol {
        return None;
    }
    let ns_name = NSString::from_str(name);
    // SAFETY: `systemImageNamed:` returns an optional autoreleased `UIImage *`.
    unsafe { msg_send![img_cls, systemImageNamed: &*ns_name] }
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
        msg_send![
            classes.menu,
            menuWithTitle: &*ns_title,
            image: None::<&AnyObject>,
            identifier: None::<&AnyObject>,
            options: options,
            children: children
        ]
    }
}

unsafe fn build_standard_menu(
    actions: EditMenuActions,
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
) -> Option<Retained<AnyObject>> {
    let list = actions.ordered_actions();
    if list.is_empty() {
        return None;
    }
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, list.len()) }?;
    for act in list {
        let title = NSString::from_str(&action_title(act));
        let block_slot = Arc::clone(slot);
        let block = RcBlock::new(move |_ui_action: *mut AnyObject| {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                if let Some(view) = block_slot.upgrade() {
                    // SAFETY: `view` is a strongly retained live `RuneView` on the main thread.
                    unsafe { handle_edit_menu_pick(&view, act) };
                }
            }));
            if caught.is_err() {
                eprintln!("rune: RuneEditMenuDelegate standard UIAction handler panicked");
            }
        });
        // SAFETY: `UIAction` factory selector was verified in `UiMenuClasses::load`.
        let ui_act: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                classes.action,
                actionWithTitle: &*title,
                image: None::<&AnyObject>,
                identifier: None::<&AnyObject>,
                handler: &*block
            ]
        };
        if let Some(ui_act) = ui_act {
            // SAFETY: `arr` is a live `NSMutableArray` and `ui_act` is a live `UIAction`.
            let _: () = unsafe { msg_send![&*arr, addObject: &*ui_act] };
        }
    }
    // SAFETY: `UIMenu` factory selector was verified in `UiMenuClasses::load`.
    unsafe { make_ui_menu(classes, "", 0, &arr) }
}

unsafe fn build_popup_node(
    node: &EditMenuNode,
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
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
                    eprintln!("rune: RuneEditMenuDelegate popup UIAction handler panicked");
                }
            });
            // SAFETY: `UIAction` factory selector was verified in `UiMenuClasses::load`.
            let action: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    classes.action,
                    actionWithTitle: &*ns_title,
                    image: image.as_deref(),
                    identifier: None::<&AnyObject>,
                    handler: &*handler
                ]
            };
            let action = action?;
            // SAFETY: freshly created `UIAction`; attribute/state setters are selector-guarded.
            unsafe {
                let attrs = attributes.uikit_attributes();
                if attrs != 0 {
                    let has_attrs: bool =
                        msg_send![&*action, respondsToSelector: sel!(setAttributes:)];
                    if has_attrs {
                        let () = msg_send![&*action, setAttributes: attrs];
                    }
                }
                let state = attributes.uikit_state();
                if state != 0 {
                    let has_state: bool =
                        msg_send![&*action, respondsToSelector: sel!(setState:)];
                    if has_state {
                        let () = msg_send![&*action, setState: state];
                    }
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
            let children = unsafe { build_popup_sections(sections, slot, classes) }?;
            // SAFETY: main thread with verified `UiMenuClasses` and live `children` array.
            let menu = unsafe { make_ui_menu(classes, title, 0, &children) }?;
            if !*enabled {
                // SAFETY: selector-guarded `setAttributes:` on freshly created `UIMenu`.
                unsafe {
                    let has_attrs: bool =
                        msg_send![&*menu, respondsToSelector: sel!(setAttributes:)];
                    if has_attrs {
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
) -> Option<Retained<AnyObject>> {
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, nodes.len()) }?;
    for node in nodes {
        // SAFETY: main thread with verified `UiMenuClasses`.
        if let Some(elem) = unsafe { build_popup_node(node, slot, classes) } {
            // SAFETY: `arr` is a live `NSMutableArray` and `elem` is a live `UIMenuElement`.
            let () = unsafe { msg_send![&*arr, addObject: &*elem] };
        }
    }
    Some(arr)
}

unsafe fn build_popup_sections(
    sections: &[Vec<EditMenuNode>],
    slot: &Arc<WakeSlot>,
    classes: &UiMenuClasses,
) -> Option<Retained<AnyObject>> {
    if sections.len() <= 1 {
        let entries = sections.first().map_or(&[][..], Vec::as_slice);
        // SAFETY: main thread with verified `UiMenuClasses`.
        return unsafe { build_popup_nodes(entries, slot, classes) };
    }
    // SAFETY: main thread with verified `NSMutableArray`.
    let arr = unsafe { new_mutable_array(classes.array, sections.len()) }?;
    for section in sections {
        // SAFETY: main thread with verified `UiMenuClasses`.
        let Some(children) = (unsafe { build_popup_nodes(section, slot, classes) }) else {
            continue;
        };
        // SAFETY: main thread with verified `UiMenuClasses` and live `children` array.
        if let Some(inline) =
            unsafe { make_ui_menu(classes, "", UI_MENU_OPTIONS_DISPLAY_INLINE, &children) }
        {
            // SAFETY: `arr` is a live `NSMutableArray` and `inline` is a live `UIMenu`.
            let () = unsafe { msg_send![&*arr, addObject: &*inline] };
        }
    }
    Some(arr)
}

extern "C" fn em_menu_for_config(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _config: *mut AnyObject,
    _suggested: *mut AnyObject,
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
        let menu = match content {
            EditMenuContent::Standard(actions) => {
                // SAFETY: main thread with verified `UiMenuClasses`.
                unsafe { build_standard_menu(actions, &state.slot, &classes) }
            }
            EditMenuContent::Popup(plan) => {
                // SAFETY: main thread with verified `UiMenuClasses`.
                unsafe {
                    build_popup_sections(&plan.sections, &state.slot, &classes)
                        .and_then(|children| make_ui_menu(&classes, "", 0, &children))
                }
            }
        };
        menu.map_or(ptr::null_mut(), Retained::autorelease_return)
    }));
    match caught {
        Ok(menu) => menu,
        Err(_) => {
            eprintln!("rune: RuneEditMenuDelegate menuForConfiguration panicked");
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
    if let Some(mc_cls) = AnyClass::get(c"UIMenuController") {
        // SAFETY: `UIMenuController.sharedMenuController` and `showMenuFromView:rect:` are
        // main-thread UIKit methods.
        let shared: *mut AnyObject = unsafe { msg_send![mc_cls, sharedMenuController] };
        if !shared.is_null() {
            // SAFETY: `shared` is non-null `UIMenuController` and `view` is a live `UIView`.
            let _: () =
                unsafe { msg_send![shared, showMenuFromView: view, rect: to_cg_rect(target_rect)] };
        }
    }
}

extern "C" fn em_target_rect_for_config(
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
        eprintln!("rune: RuneEditMenuDelegate targetRectForConfiguration panicked");
        to_cg_rect([0.0, 0.0, 2.0, 18.0])
    })
}

extern "C" fn em_will_dismiss(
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
        eprintln!("rune: RuneEditMenuDelegate willDismissMenuForConfiguration panicked");
    }
}

extern "C" fn em_dealloc(this: *mut AnyObject, _cmd: Sel) {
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
            if let Some(superclass) = AnyClass::get(c"NSObject") {
                let _: () = msg_send![super(&*this, superclass), dealloc];
            }
        }
    }));
    if caught.is_err() {
        eprintln!("rune: RuneEditMenuDelegate dealloc panicked");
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
            let interaction_cls = AnyClass::get(c"UIEditMenuInteraction")?;
            let del_cls = edit_menu_delegate_class();
            // SAFETY: `RuneEditMenuDelegate` inherits `NSObject.new`, returning +1 owned or nil.
            let raw_del: *mut AnyObject = unsafe { msg_send![del_cls, new] };
            // SAFETY: `raw_del` is a +1 owned instance from `new`.
            let del = unsafe { Retained::from_raw(raw_del)? };
            let state = Box::into_raw(Box::new(DelegateState {
                slot: Arc::clone(slot),
                content: RefCell::new(EditMenuContent::default()),
                target_rect: Cell::new([0.0, 0.0, 2.0, 18.0]),
            }));
            // SAFETY: `del` is a live `RuneEditMenuDelegate`; `state` is freed in `em_dealloc`.
            unsafe {
                set_state_ptr(&*del, state);
            }
            // SAFETY: `UIEditMenuInteraction.alloc.initWithDelegate:` returns +1 owned or nil.
            let alloc: *mut AnyObject = unsafe { msg_send![interaction_cls, alloc] };
            if alloc.is_null() {
                return None;
            }
            // SAFETY: `alloc` is non-null and `del` conforms to `UIEditMenuInteractionDelegate`.
            let raw_int: *mut AnyObject = unsafe { msg_send![alloc, initWithDelegate: &*del] };
            // SAFETY: `raw_int` is a +1 owned instance from `initWithDelegate:`.
            let interaction = unsafe { Retained::from_raw(raw_int)? };
            // SAFETY: `view` is a live `UIView` and `interaction` is a live `UIEditMenuInteraction`.
            let _: () = unsafe { msg_send![view, addInteraction: &*interaction] };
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
            if let Some(cfg_cls) = AnyClass::get(c"UIEditMenuConfiguration") {
                let pt = CGPoint {
                    x: source_point.0 as CGFloat,
                    y: source_point.1 as CGFloat,
                };
                // SAFETY: `UIEditMenuConfiguration` factory selector on verified class.
                let cfg: Option<Retained<AnyObject>> = unsafe {
                    msg_send![
                        cfg_cls,
                        configurationWithIdentifier: None::<&AnyObject>,
                        sourcePoint: pt
                    ]
                };
                if let Some(cfg) = cfg {
                    // SAFETY: `interaction` is live and `cfg` is a live `UIEditMenuConfiguration`.
                    let _: () = unsafe {
                        msg_send![&**interaction, presentEditMenuWithConfiguration: &*cfg]
                    };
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
                unsafe { msg_send![&**interaction, updateVisibleMenuPositionAnimated: true] };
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
        if let Some(mc_cls) = AnyClass::get(c"UIMenuController") {
            // SAFETY: `UIMenuController.sharedMenuController` on main thread.
            let shared: *mut AnyObject = unsafe { msg_send![mc_cls, sharedMenuController] };
            if !shared.is_null() {
                // SAFETY: `shared` is non-null and `view` is a live `UIView`.
                let _: () = unsafe { msg_send![shared, hideMenuFromView: view] };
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
            let _: () = unsafe { msg_send![view, removeInteraction: &*interaction] };
        }
        self.delegate = None;
    }
}