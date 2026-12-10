use std::cell::Cell;
use std::ffi::{CStr, c_void};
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
use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::edit_actions::EditAction;
use crate::platform::ios::view::{handle_edit_menu_dismissed, handle_edit_menu_pick};

use super::EditMenuActions;

const DELEGATE_STATE_IVAR: &CStr = c"_runeEditMenuState";

struct DelegateState {
    slot: Arc<WakeSlot>,
    actions: Cell<EditMenuActions>,
    target_rect: Cell<[f32; 4]>,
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
    let raw: *mut c_void = unsafe { *ivar.load::<*mut c_void>(obj) };
    raw.cast::<DelegateState>()
}

unsafe fn set_state_ptr(obj: &mut AnyObject, ptr: *mut DelegateState) {
    if let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) {
        unsafe { *ivar.load_mut::<*mut c_void>(obj) = ptr.cast::<c_void>() };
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

extern "C" fn em_menu_for_config(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _config: *mut AnyObject,
    _suggested: *mut AnyObject,
) -> *mut AnyObject {
    if this.is_null() {
        return ptr::null_mut();
    }
    let ptr = unsafe { state_ptr(&*this) };
    if ptr.is_null() {
        return ptr::null_mut();
    }
    let state = unsafe { &*ptr };
    let actions = state.actions.get().ordered_actions();
    if actions.is_empty() {
        return ptr::null_mut();
    }
    let (Some(menu_cls), Some(action_cls), Some(arr_cls)) = (
        AnyClass::get(c"UIMenu"),
        AnyClass::get(c"UIAction"),
        AnyClass::get(c"NSMutableArray"),
    ) else {
        return ptr::null_mut();
    };
    let alloc: *mut AnyObject = unsafe { msg_send![arr_cls, alloc] };
    let raw_arr: *mut AnyObject = unsafe { msg_send![alloc, initWithCapacity: actions.len()] };
    let Some(arr) = (unsafe { Retained::from_raw(raw_arr) }) else {
        return ptr::null_mut();
    };
    for act in actions {
        let title = NSString::from_str(&action_title(act));
        let slot = Arc::clone(&state.slot);
        let block = RcBlock::new(move |_ui_action: *mut AnyObject| {
            if let Some(view) = slot.upgrade() {
                unsafe { handle_edit_menu_pick(&view, act) };
            }
        });
        let ui_act: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                action_cls,
                actionWithTitle: &*title,
                image: ptr::null::<AnyObject>(),
                identifier: ptr::null::<AnyObject>(),
                handler: &*block
            ]
        };
        if let Some(ui_act) = ui_act {
            let _: () = unsafe { msg_send![&*arr, addObject: &*ui_act] };
        }
    }
    let menu: Option<Retained<AnyObject>> = unsafe { msg_send![menu_cls, menuWithChildren: &*arr] };
    menu.map_or(ptr::null_mut(), Retained::autorelease_return)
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
        let shared: *mut AnyObject = unsafe { msg_send![mc_cls, sharedMenuController] };
        if !shared.is_null() {
            let _: () = unsafe { msg_send![shared, showMenuFromView: view, rect: to_cg_rect(target_rect)] };
        }
    }
}

extern "C" fn em_target_rect_for_config(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _config: *mut AnyObject,
) -> CGRect {
    let rect = if !this.is_null() {
        let ptr = unsafe { state_ptr(&*this) };
        if !ptr.is_null() { unsafe { (*ptr).target_rect.get() } } else { [0.0, 0.0, 2.0, 18.0] }
    } else {
        [0.0, 0.0, 2.0, 18.0]
    };
    to_cg_rect(rect)
}

extern "C" fn em_will_dismiss(
    this: *mut AnyObject,
    _cmd: Sel,
    _interaction: *mut AnyObject,
    _config: *mut AnyObject,
    _animator: *mut AnyObject,
) {
    if this.is_null() {
        return;
    }
    let ptr = unsafe { state_ptr(&*this) };
    if ptr.is_null() {
        return;
    }
    let slot = Arc::clone(unsafe { &(*ptr).slot });
    if let Some(view) = slot.upgrade() {
        unsafe { handle_edit_menu_dismissed(&view) };
    }
}

extern "C" fn em_dealloc(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    unsafe {
        let ptr = state_ptr(&*this);
        if !ptr.is_null() {
            set_state_ptr(&mut *this, ptr::null_mut());
            let _ = Box::from_raw(ptr);
        }
        if let Some(superclass) = AnyClass::get(c"NSObject") {
            let _: () = msg_send![super(&*this, superclass), dealloc];
        }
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
            let raw_del: *mut AnyObject = unsafe { msg_send![del_cls, new] };
            let del = unsafe { Retained::from_raw(raw_del)? };
            let state = Box::into_raw(Box::new(DelegateState {
                slot: Arc::clone(slot),
                actions: Cell::new(EditMenuActions::NONE),
                target_rect: Cell::new([0.0, 0.0, 2.0, 18.0]),
            }));
            unsafe {
                set_state_ptr(&mut *Retained::as_ptr(&del).cast_mut(), state);
            }
            let alloc: *mut AnyObject = unsafe { msg_send![interaction_cls, alloc] };
            let raw_int: *mut AnyObject = unsafe { msg_send![alloc, initWithDelegate: &*del] };
            let interaction = unsafe { Retained::from_raw(raw_int)? };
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
        actions: EditMenuActions,
    ) {
        if let Some((interaction, del)) = (unsafe { self.ensure_interaction(view, slot) }) {
            let ptr = unsafe { state_ptr(&**del) };
            if !ptr.is_null() {
                unsafe {
                    (*ptr).actions.set(actions);
                    (*ptr).target_rect.set(target_rect);
                }
            }
            if let Some(cfg_cls) = AnyClass::get(c"UIEditMenuConfiguration") {
                let pt = CGPoint {
                    x: source_point.0 as CGFloat,
                    y: source_point.1 as CGFloat,
                };
                let cfg: Option<Retained<AnyObject>> = unsafe {
                    msg_send![
                        cfg_cls,
                        configurationWithIdentifier: ptr::null::<AnyObject>(),
                        sourcePoint: pt
                    ]
                };
                if let Some(cfg) = cfg {
                    let _: () = unsafe {
                        msg_send![&**interaction, presentEditMenuWithConfiguration: &*cfg]
                    };
                }
            }
            return;
        }

        // iOS 15 fallback: `UIMenuController` drives `RuneView`'s `canPerformAction:withSender:`.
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
        actions: EditMenuActions,
    ) {
        if let (Some(interaction), Some(del)) =
            (self.interaction.as_ref(), self.delegate.as_ref())
        {
            let ptr = unsafe { state_ptr(&**del) };
            if !ptr.is_null() {
                unsafe {
                    (*ptr).actions.set(actions);
                    (*ptr).target_rect.set(target_rect);
                }
            }
            let _: () =
                unsafe { msg_send![&**interaction, updateVisibleMenuPositionAnimated: true] };
            return;
        }
        unsafe { show_legacy_menu(view, target_rect) };
    }

    /// Dismisses the currently visible edit menu.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread after releasing `cell.inner`.
    pub(in crate::platform::ios) unsafe fn dismiss(&mut self, view: &AnyObject) {
        if let Some(interaction) = self.interaction.as_ref() {
            let _: () = unsafe { msg_send![&**interaction, dismissMenu] };
            return;
        }
        if let Some(mc_cls) = AnyClass::get(c"UIMenuController") {
            let shared: *mut AnyObject = unsafe { msg_send![mc_cls, sharedMenuController] };
            if !shared.is_null() {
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
            let _: () = unsafe { msg_send![&*interaction, dismissMenu] };
            let _: () = unsafe { msg_send![view, removeInteraction: &*interaction] };
        }
        self.delegate = None;
    }
}
