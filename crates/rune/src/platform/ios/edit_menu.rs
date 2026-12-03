//! iOS native edit menu (`UIEditMenuInteraction` on iOS 16+ with `UIMenuController` fallback on
//! iOS 15), presenting Copy / Cut / Paste / Select All (and Undo / Redo on three-finger tap)
//! anchored at the active selection rect and wired into S3's [`EditAction`] & clipboard pipeline.
//!
//! Pure action availability, anchor-rect computation, and state transitions compile on every
//! target so host unit tests verify every edit-menu path without a device or simulator.

use crate::PopupMenu;
use crate::machine::Effects;
use crate::runtime::selection::touch_ui::TouchSelectionSnapshot;

use super::edit_actions::EditAction;

/// Bitmask of enabled standard editing actions for the iOS edit menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EditMenuActions(pub(crate) u32);

impl EditMenuActions {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const CUT: u32 = 1 << 0;
    pub(crate) const COPY: u32 = 1 << 1;
    pub(crate) const PASTE: u32 = 1 << 2;
    pub(crate) const SELECT_ALL: u32 = 1 << 3;
    pub(crate) const UNDO: u32 = 1 << 4;
    pub(crate) const REDO: u32 = 1 << 5;

    #[inline]
    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub(crate) const fn contains(self, bit: u32) -> bool {
        (self.0 & bit) != 0
    }

    /// Builds an [`EditMenuActions`] bitmask from live `can_perform_edit_action` flags.
    pub(crate) const fn from_flags(
        can_cut: bool,
        can_copy: bool,
        can_paste: bool,
        can_select_all: bool,
        can_undo: bool,
        can_redo: bool,
    ) -> Self {
        let mut bits = 0u32;
        if can_cut { bits |= Self::CUT; }
        if can_copy { bits |= Self::COPY; }
        if can_paste { bits |= Self::PASTE; }
        if can_select_all { bits |= Self::SELECT_ALL; }
        if can_undo { bits |= Self::UNDO; }
        if can_redo { bits |= Self::REDO; }
        Self(bits)
    }

    /// Extracts standard iOS edit-menu actions from a Rune text `PopupMenu` (returned by
    /// `RuntimeCore::take_text_menu`), suppressing Select All when `can_select_all` is false.
    pub(crate) fn from_popup_menu(menu: &PopupMenu, can_select_all: bool) -> Self {
        let mut bits = 0u32;
        if menu.find("cut").is_some_and(|i| i.is_enabled()) {
            bits |= Self::CUT;
        }
        if menu.find("copy").is_some_and(|i| i.is_enabled()) {
            bits |= Self::COPY;
        }
        if menu.find("paste").is_some_and(|i| i.is_enabled()) {
            bits |= Self::PASTE;
        }
        if can_select_all && menu.find("select-all").is_some_and(|i| i.is_enabled()) {
            bits |= Self::SELECT_ALL;
        }
        Self(bits)
    }

    /// Returns enabled [`EditAction`]s in standard iOS edit-menu order.
    pub(crate) fn ordered_actions(self) -> Vec<EditAction> {
        let mut out = Vec::with_capacity(6);
        if self.contains(Self::CUT) { out.push(EditAction::Cut); }
        if self.contains(Self::COPY) { out.push(EditAction::Copy); }
        if self.contains(Self::PASTE) { out.push(EditAction::Paste); }
        if self.contains(Self::SELECT_ALL) { out.push(EditAction::SelectAll); }
        if self.contains(Self::UNDO) { out.push(EditAction::Undo); }
        if self.contains(Self::REDO) { out.push(EditAction::Redo); }
        out
    }

    /// Maps an [`EditAction`] to its corresponding Rune `PopupMenu` item id (if any).
    pub(crate) const fn popup_item_id(action: EditAction) -> Option<&'static str> {
        match action {
            EditAction::Cut => Some("cut"),
            EditAction::Copy => Some("copy"),
            EditAction::Paste => Some("paste"),
            EditAction::SelectAll => Some("select-all"),
            EditAction::Undo | EditAction::Redo => None,
        }
    }
}

/// Computes `(target_rect [x, y, w, h], source_point (x, y))` in view points for anchoring
/// `UIEditMenuInteraction` above the active selection or caret.
pub(crate) fn anchor_for_selection(
    snapshot: Option<&TouchSelectionSnapshot>,
    caret_rect: [f32; 4],
    viewport: (f32, f32),
) -> ([f32; 4], (f32, f32)) {
    let raw = if let Some(s) = snapshot
        && (s.content_rect[2] > s.content_rect[0] || s.content_rect[3] > s.content_rect[1])
    {
        [
            s.content_rect[0],
            s.content_rect[1],
            (s.content_rect[2] - s.content_rect[0]).max(2.0),
            (s.content_rect[3] - s.content_rect[1]).max(18.0),
        ]
    } else if let Some(s) = snapshot
        && s.start.visible
    {
        [
            s.start.x,
            s.start.top,
            2.0,
            (s.start.bottom - s.start.top).max(18.0),
        ]
    } else {
        let x = if caret_rect[0].is_finite() { caret_rect[0] } else { 0.0 };
        let y = if caret_rect[1].is_finite() { caret_rect[1] } else { 0.0 };
        let w = if caret_rect[2].is_finite() && caret_rect[2] > 0.0 {
            caret_rect[2]
        } else {
            2.0
        };
        let h = if caret_rect[3].is_finite() && caret_rect[3] > 0.0 {
            caret_rect[3]
        } else {
            18.0
        };
        [x, y, w, h]
    };

    let max_x = if viewport.0.is_finite() && viewport.0 > 0.0 {
        viewport.0
    } else {
        raw[0] + raw[2]
    };
    let max_y = if viewport.1.is_finite() && viewport.1 > 0.0 {
        viewport.1
    } else {
        raw[1] + raw[3]
    };

    let x0 = raw[0].clamp(0.0, max_x);
    let y0 = raw[1].clamp(0.0, max_y);
    let x1 = (raw[0] + raw[2]).clamp(x0, max_x);
    let y1 = (raw[1] + raw[3]).clamp(y0, max_y);
    let target_rect = [x0, y0, (x1 - x0).max(2.0), (y1 - y0).max(18.0)];
    let source_point = (x0 + (x1 - x0) * 0.5, y0);
    (target_rect, source_point)
}

#[inline]
fn rect_moved(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() > 1.0
        || (a[1] - b[1]).abs() > 1.0
        || (a[2] - b[2]).abs() > 1.0
        || (a[3] - b[3]).abs() > 1.0
}

/// Explicit visibility state of the iOS native edit menu.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum EditMenuPhase {
    #[default]
    Hidden,
    Visible {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        actions: EditMenuActions,
        has_pending_popup: bool,
    },
}

/// State wrapper for one `RuneView`'s edit menu.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EditMenuState {
    pub(crate) phase: EditMenuPhase,
}

/// Input events routed into [`EditMenuState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EditMenuEvent {
    /// Request to present (or refresh) the edit menu at `(target_rect, source_point)`.
    Show {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        actions: EditMenuActions,
        has_pending_popup: bool,
    },
    /// Toggle visibility (e.g. three-finger tap): dismiss if open, otherwise show.
    Toggle {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        actions: EditMenuActions,
    },
    /// Post-frame sync: dismiss if actions disappeared, or update position if selection scrolled.
    Sync {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        actions: EditMenuActions,
    },
    /// Programmatically hide (handle drag began, typing started, backgrounded, or detached).
    Hide,
    /// UIKit notified us via `willDismissMenuForConfiguration:animator:` that the menu closed.
    UiKitDismissed,
    /// User tapped an action inside the edit menu.
    ActionPicked(EditAction),
}

/// Declarative side effects emitted by [`step_edit_menu`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EditMenuEffect {
    /// Present `UIEditMenuInteraction` with `actions` anchored at `(target_rect, source_point)`.
    Present {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        actions: EditMenuActions,
    },
    /// Reposition an already-visible `UIEditMenuInteraction` (`updateVisibleMenuPositionAnimated:`).
    UpdatePosition {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        actions: EditMenuActions,
    },
    /// Dismiss the currently visible `UIEditMenuInteraction`.
    Dismiss,
    /// Resolve Rune's open `text_menu` popup request (`Some("copy")` / `None` on cancel).
    ResolvePopup(Option<&'static str>),
    /// Dispatch an [`EditAction`] directly via S3's `perform_edit_action`.
    DispatchAction(EditAction),
}

impl EditMenuState {
    #[inline]
    pub(crate) fn is_visible(&self) -> bool {
        matches!(self.phase, EditMenuPhase::Visible { .. })
    }
}

/// Pure transition function for the iOS native edit menu.
pub(crate) fn step_edit_menu(
    state: &mut EditMenuState,
    event: EditMenuEvent,
) -> Effects<EditMenuEffect> {
    let mut effects = Effects::none();
    match event {
        EditMenuEvent::Show {
            target_rect,
            source_point,
            actions,
            has_pending_popup,
        } => {
            if actions.is_empty() {
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                if let EditMenuPhase::Visible {
                    has_pending_popup: prev_popup,
                    ..
                } = state.phase
                {
                    state.phase = EditMenuPhase::Hidden;
                    if prev_popup {
                        effects.push(EditMenuEffect::ResolvePopup(None));
                    }
                    effects.push(EditMenuEffect::Dismiss);
                }
                return effects;
            }
            if let EditMenuPhase::Visible {
                has_pending_popup: prev_popup,
                ..
            } = state.phase
                && prev_popup
                && !has_pending_popup
            {
                effects.push(EditMenuEffect::ResolvePopup(None));
            }
            state.phase = EditMenuPhase::Visible {
                target_rect,
                source_point,
                actions,
                has_pending_popup,
            };
            effects.push(EditMenuEffect::Present {
                target_rect,
                source_point,
                actions,
            });
        }
        EditMenuEvent::Toggle {
            target_rect,
            source_point,
            actions,
        } => {
            if let EditMenuPhase::Visible {
                has_pending_popup, ..
            } = state.phase
            {
                state.phase = EditMenuPhase::Hidden;
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                effects.push(EditMenuEffect::Dismiss);
            } else if !actions.is_empty() {
                state.phase = EditMenuPhase::Visible {
                    target_rect,
                    source_point,
                    actions,
                    has_pending_popup: false,
                };
                effects.push(EditMenuEffect::Present {
                    target_rect,
                    source_point,
                    actions,
                });
            }
        }
        EditMenuEvent::Sync {
            target_rect,
            source_point,
            actions,
        } => {
            let EditMenuPhase::Visible {
                target_rect: prev_rect,
                actions: prev_actions,
                has_pending_popup,
                ..
            } = state.phase
            else {
                return effects;
            };
            if actions.is_empty() {
                state.phase = EditMenuPhase::Hidden;
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                effects.push(EditMenuEffect::Dismiss);
                return effects;
            }
            if actions != prev_actions {
                state.phase = EditMenuPhase::Visible {
                    target_rect,
                    source_point,
                    actions,
                    has_pending_popup,
                };
                effects.push(EditMenuEffect::Present {
                    target_rect,
                    source_point,
                    actions,
                });
            } else if rect_moved(prev_rect, target_rect) {
                state.phase = EditMenuPhase::Visible {
                    target_rect,
                    source_point,
                    actions,
                    has_pending_popup,
                };
                effects.push(EditMenuEffect::UpdatePosition {
                    target_rect,
                    source_point,
                    actions,
                });
            }
        }
        EditMenuEvent::Hide => {
            if let EditMenuPhase::Visible {
                has_pending_popup, ..
            } = state.phase
            {
                state.phase = EditMenuPhase::Hidden;
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                effects.push(EditMenuEffect::Dismiss);
            }
        }
        EditMenuEvent::UiKitDismissed => {
            if let EditMenuPhase::Visible {
                has_pending_popup, ..
            } = state.phase
            {
                state.phase = EditMenuPhase::Hidden;
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
            }
        }
        EditMenuEvent::ActionPicked(action) => {
            let has_pending_popup = match state.phase {
                EditMenuPhase::Visible {
                    has_pending_popup, ..
                } => has_pending_popup,
                EditMenuPhase::Hidden => false,
            };
            state.phase = EditMenuPhase::Hidden;
            if has_pending_popup && let Some(id) = EditMenuActions::popup_item_id(action) {
                effects.push(EditMenuEffect::ResolvePopup(Some(id)));
            } else {
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                effects.push(EditMenuEffect::DispatchAction(action));
            }
        }
    }
    effects
}

// ── UIKit `UIEditMenuInteraction` (iOS 16+) with iOS 15 `UIMenuController` fallback ─────────

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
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
}

#[cfg(target_os = "ios")]
pub(in crate::platform::ios) use uikit::EditMenuHost;