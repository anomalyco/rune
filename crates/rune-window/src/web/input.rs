//! DOM pointer, coalesced move, wheel, keyboard, and focus listeners for a Web canvas.

use std::any::Any;
use std::cell::{Cell, OnceCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use rune_alloc::bitflags;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    Document, Element, Event, EventTarget, FocusEvent, HtmlCanvasElement, KeyboardEvent,
    MouseEvent, Node, PointerEvent, WheelEvent, Window,
};

use crate::dpi::{LogicalPosition, PhysicalPosition, Position};
use crate::event::{
    DeviceEvent, DeviceId, ElementState, Force, MouseButton, MouseScrollDelta, MouseScrollSource, RawKeyEvent, Touch,
    TouchPhase, WindowEvent,
};
use crate::keyboard::{Modifiers, ModifiersState};

use super::canvas::{EventListenerHandle, OwnedFocusPredicate};
use super::event_loop::{EventBatchGuard, RunnerCore};
use super::turn_queue::{WebFocusAction, WebFocusInput, step_web_focus};
use super::{BrowserEngine, browser_engine, keyboard, scale_factor};

/// Zero-extends a signed 32-bit DOM `PointerEvent.pointerId` via `u32` so negative iOS Safari
/// IDs match JS `pointerId >>> 0` instead of sign-extending into `0xFFFF_FFFF_...`.
#[inline]
const fn web_pointer_id(raw: i32) -> u64 {
    raw as u32 as u64
}

#[inline]
fn event_time(event: &Event) -> Option<Duration> {
    Duration::try_from_secs_f64(event.time_stamp() / 1000.0).ok()
}

#[inline]
fn begin_batch(core: &Weak<RunnerCore>) -> Option<EventBatchGuard> {
    core.upgrade().map(|c| c.begin_batch())
}

bitflags! {
    /// W3C Pointer Events `buttons` bitmask.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) struct ButtonsState: u16 {
        const LEFT    = 0b00001;
        const RIGHT   = 0b00010;
        const MIDDLE  = 0b00100;
        const BACK    = 0b01000;
        const FORWARD = 0b10000;
    }
}

crate::impl_flags_debug!(ButtonsState);

const STANDARD_BUTTON_BITS: [(ButtonsState, MouseButton); 5] = [
    (ButtonsState::LEFT, MouseButton::Left),
    (ButtonsState::RIGHT, MouseButton::Right),
    (ButtonsState::MIDDLE, MouseButton::Middle),
    (ButtonsState::BACK, MouseButton::Back),
    (ButtonsState::FORWARD, MouseButton::Forward),
];

impl From<MouseButton> for ButtonsState {
    fn from(btn: MouseButton) -> Self {
        match btn {
            MouseButton::Left => Self::LEFT,
            MouseButton::Right => Self::RIGHT,
            MouseButton::Middle => Self::MIDDLE,
            MouseButton::Back => Self::BACK,
            MouseButton::Forward => Self::FORWARD,
            MouseButton::Other(bits) => Self::from_bits_retain(bits),
        }
    }
}

pub(crate) fn mouse_button_id(btn: MouseButton) -> u32 {
    match btn {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
        MouseButton::Other(v) => u32::from(v),
    }
}

pub(crate) fn mouse_buttons(event: &MouseEvent) -> ButtonsState {
    ButtonsState::from_bits_retain(event.buttons())
}

pub(crate) fn mouse_button(event: &MouseEvent) -> Option<MouseButton> {
    match event.button() {
        -1 => None,
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Middle),
        2 => Some(MouseButton::Right),
        3 => Some(MouseButton::Back),
        4 => Some(MouseButton::Forward),
        n => u16::try_from(n).ok().map(MouseButton::Other),
    }
}

pub(crate) fn mouse_offset_position(event: &MouseEvent) -> LogicalPosition<f64> {
    #[wasm_bindgen]
    extern "C" {
        type MouseEventOffsetExt;
        #[wasm_bindgen(method, getter, js_name = offsetX)]
        fn offset_x(this: &MouseEventOffsetExt) -> f64;
        #[wasm_bindgen(method, getter, js_name = offsetY)]
        fn offset_y(this: &MouseEventOffsetExt) -> f64;
    }
    let ext: &MouseEventOffsetExt = event.unchecked_ref();
    LogicalPosition::new(ext.offset_x(), ext.offset_y())
}

pub(crate) fn mouse_client_position(event: &MouseEvent) -> LogicalPosition<f64> {
    #[wasm_bindgen]
    extern "C" {
        type MouseEventClientExt;
        #[wasm_bindgen(method, getter, js_name = clientX)]
        fn client_x(this: &MouseEventClientExt) -> f64;
        #[wasm_bindgen(method, getter, js_name = clientY)]
        fn client_y(this: &MouseEventClientExt) -> f64;
    }
    let ext: &MouseEventClientExt = event.unchecked_ref();
    LogicalPosition::new(ext.client_x(), ext.client_y())
}

/// Samples the canvas padding-box origin once per outer `pointermove` so coalesced coordinates
/// avoid per-sample layout hit-tests and WebKit/Gecko undispatched-event offset jumps.
pub(crate) fn canvas_origin(canvas: &HtmlCanvasElement) -> LogicalPosition<f64> {
    let rect = canvas.get_bounding_client_rect();
    LogicalPosition::new(
        rect.left() + f64::from(canvas.client_left()),
        rect.top() + f64::from(canvas.client_top()),
    )
}

pub(crate) fn mouse_position_in_origin(
    event: &MouseEvent,
    origin: LogicalPosition<f64>,
) -> LogicalPosition<f64> {
    let client = mouse_client_position(event);
    LogicalPosition::new(client.x - origin.x, client.y - origin.y)
}

pub(crate) fn has_coalesced_events_support(event: &PointerEvent) -> bool {
    thread_local! {
        static SUPPORTED: OnceCell<bool> = const { OnceCell::new() };
    }
    SUPPORTED.with(|cell| {
        *cell.get_or_init(|| {
            #[wasm_bindgen]
            extern "C" {
                type CoalescedExt;
                #[wasm_bindgen(method, getter, js_name = getCoalescedEvents)]
                fn get_coalesced(this: &CoalescedExt) -> JsValue;
            }
            !event.unchecked_ref::<CoalescedExt>().get_coalesced().is_undefined()
        })
    })
}

/// Invokes `f` for each coalesced pointer sample when supported and non-empty, or directly for
/// `event` (for Safari/iOS where `getCoalescedEvents()` is absent or empty) with zero heap
/// `Vec` allocations on every 120–240 Hz `pointermove`.
pub(crate) fn for_each_pointer_move(event: PointerEvent, mut f: impl FnMut(PointerEvent)) {
    if has_coalesced_events_support(&event) {
        let coalesced = event.get_coalesced_events();
        let len = coalesced.length();
        if len > 0 {
            for i in 0..len {
                f(PointerEvent::unchecked_from_js(coalesced.get(i)));
            }
            return;
        }
    }
    f(event);
}

/// Browser-normalized pointer delta extractor (Gecko coalesced `clientX/Y` workaround).
pub(crate) enum MouseDelta {
    Chromium,
    Gecko { old_position: LogicalPosition<f64>, old_delta: LogicalPosition<f64> },
    Other,
}

impl MouseDelta {
    pub(crate) fn init(window: &Window, event: &PointerEvent) -> Self {
        match browser_engine(window) {
            Some(BrowserEngine::Chromium) => Self::Chromium,
            Some(BrowserEngine::Gecko) if has_coalesced_events_support(event) => Self::Gecko {
                old_position: mouse_client_position(event),
                old_delta: LogicalPosition::new(f64::from(event.movement_x()), f64::from(event.movement_y())),
            },
            _ => Self::Other,
        }
    }

    pub(crate) fn delta(&mut self, event: &MouseEvent) -> Position {
        match self {
            Self::Chromium => PhysicalPosition::new(event.movement_x(), event.movement_y()).into(),
            Self::Gecko { old_position, old_delta } => {
                let new_position = mouse_client_position(event);
                let dx = new_position.x - old_position.x + old_delta.x;
                let dy = new_position.y - old_position.y + old_delta.y;
                *old_position = new_position;
                *old_delta = LogicalPosition::new(0.0, 0.0);
                LogicalPosition::new(dx, dy).into()
            }
            Self::Other => LogicalPosition::new(f64::from(event.movement_x()), f64::from(event.movement_y())).into(),
        }
    }
}

pub(crate) fn wheel_delta(window: &Window, event: &WheelEvent) -> Option<MouseScrollDelta> {
    let (x, y) = (-event.delta_x(), -event.delta_y());
    match event.delta_mode() {
        WheelEvent::DOM_DELTA_LINE => Some(MouseScrollDelta::LineDelta(x as f32, y as f32)),
        WheelEvent::DOM_DELTA_PIXEL => {
            Some(MouseScrollDelta::PixelDelta(LogicalPosition::new(x, y).to_physical(scale_factor(window))))
        }
        _ => None,
    }
}

fn wheel_inverted(event: &WheelEvent) -> Option<bool> {
    thread_local! {
        static KEY: JsValue = JsValue::from_str("webkitDirectionInvertedFromDevice");
    }
    KEY.with(|key| js_sys::Reflect::get(event.as_ref(), key).ok()?.as_bool())
}

struct ModifierAtoms {
    caps_lock: JsValue,
    num_lock: JsValue,
    scroll_lock: JsValue,
    alt_graph: JsValue,
    hyper: JsValue,
    touch: JsValue,
    mouse: JsValue,
}

impl ModifierAtoms {
    fn init() -> Self {
        Self {
            caps_lock: JsValue::from_str("CapsLock"),
            num_lock: JsValue::from_str("NumLock"),
            scroll_lock: JsValue::from_str("ScrollLock"),
            alt_graph: JsValue::from_str("AltGraph"),
            hyper: JsValue::from_str("Hyper"),
            touch: JsValue::from_str("touch"),
            mouse: JsValue::from_str("mouse"),
        }
    }
}

fn with_modifier_atoms<R>(f: impl FnOnce(&ModifierAtoms) -> R) -> R {
    thread_local! {
        static ATOMS: OnceCell<ModifierAtoms> = const { OnceCell::new() };
    }
    ATOMS.with(|cell| f(cell.get_or_init(ModifierAtoms::init)))
}

#[wasm_bindgen]
extern "C" {
    type ModifierStateExt;
    #[wasm_bindgen(method, js_name = getModifierState)]
    fn get_modifier_state_js(this: &ModifierStateExt, key: &JsValue) -> bool;

    type PointerTypeExt;
    #[wasm_bindgen(method, getter, js_name = pointerType)]
    fn pointer_type_raw(this: &PointerTypeExt) -> JsValue;

    type ShadowRootHostExt;
    #[wasm_bindgen(method, getter, js_name = host)]
    fn shadow_host(this: &ShadowRootHostExt) -> Option<Element>;
}

fn canvas_shadow_root(canvas: &HtmlCanvasElement, document: &Document) -> Option<(Node, EventTarget)> {
    let root = canvas.get_root_node();
    let doc_node: &Node = document.as_ref();
    let canvas_node: &Node = canvas.as_ref();
    if root == *doc_node || root == *canvas_node {
        return None;
    }
    let mut host = root.unchecked_ref::<ShadowRootHostExt>().shadow_host()?;
    loop {
        let parent_root = host.get_root_node();
        let host_node: &Node = host.as_ref();
        if parent_root == *doc_node || parent_root == *host_node {
            break;
        }
        let Some(outer) = parent_root.unchecked_ref::<ShadowRootHostExt>().shadow_host() else {
            break;
        };
        host = outer;
    }
    Some((root, host.into()))
}

#[inline]
fn pointer_type_js(e: &PointerEvent) -> JsValue {
    e.unchecked_ref::<PointerTypeExt>().pointer_type_raw()
}

#[inline]
fn is_touch_pointer(e: &PointerEvent) -> bool {
    let ptype = pointer_type_js(e);
    with_modifier_atoms(|a| ptype == a.touch)
}

const LOCK_MODIFIERS: ModifiersState = ModifiersState::CAPS_LOCK
    .union(ModifiersState::NUM_LOCK)
    .union(ModifiersState::SCROLL_LOCK)
    .union(ModifiersState::ALT_GRAPH)
    .union(ModifiersState::HYPER);

fn modifiers_from_ext(
    shift: bool,
    ctrl: bool,
    alt: bool,
    meta: bool,
    ext: &ModifierStateExt,
) -> ModifiersState {
    with_modifier_atoms(|a| {
        let mut state = ModifiersState::empty();
        if shift { state |= ModifiersState::SHIFT; }
        if ctrl { state |= ModifiersState::CONTROL; }
        if alt { state |= ModifiersState::ALT; }
        if meta { state |= ModifiersState::SUPER; }
        if ext.get_modifier_state_js(&a.caps_lock) { state |= ModifiersState::CAPS_LOCK; }
        if ext.get_modifier_state_js(&a.num_lock) { state |= ModifiersState::NUM_LOCK; }
        if ext.get_modifier_state_js(&a.scroll_lock) { state |= ModifiersState::SCROLL_LOCK; }
        if ext.get_modifier_state_js(&a.alt_graph) { state |= ModifiersState::ALT_GRAPH; }
        if ext.get_modifier_state_js(&a.hyper) { state |= ModifiersState::HYPER; }
        state
    })
}

fn pointer_modifiers(e: &PointerEvent, is_touch: bool, prev: ModifiersState) -> ModifiersState {
    if is_touch {
        let mut state = prev & LOCK_MODIFIERS;
        if e.shift_key() { state |= ModifiersState::SHIFT; }
        if e.ctrl_key() { state |= ModifiersState::CONTROL; }
        if e.alt_key() { state |= ModifiersState::ALT; }
        if e.meta_key() { state |= ModifiersState::SUPER; }
        return state;
    }
    mouse_modifiers(e)
}

pub(crate) fn keyboard_modifiers(e: &KeyboardEvent) -> ModifiersState {
    modifiers_from_ext(e.shift_key(), e.ctrl_key(), e.alt_key(), e.meta_key(), e.unchecked_ref())
}

pub(crate) fn mouse_modifiers(e: &MouseEvent) -> ModifiersState {
    modifiers_from_ext(e.shift_key(), e.ctrl_key(), e.alt_key(), e.meta_key(), e.unchecked_ref())
}

fn sync_mods(next: ModifiersState, mods: &Cell<ModifiersState>, emit: &dyn Fn(WindowEvent)) {
    if mods.replace(next) != next {
        emit(WindowEvent::ModifiersChanged(Modifiers::from(next)));
    }
}

fn emit_chorded_button_diff(
    prev: ButtonsState,
    next: ButtonsState,
    skip: Option<MouseButton>,
    device_id: DeviceId,
    time: Option<Duration>,
    emit: &dyn Fn(WindowEvent),
) {
    let diff = prev ^ next;
    if diff.is_empty() {
        return;
    }
    for (bit, btn) in STANDARD_BUTTON_BITS {
        if diff.contains(bit) && skip != Some(btn) {
            let state = if next.contains(bit) { ElementState::Pressed } else { ElementState::Released };
            emit(WindowEvent::MouseInput { device_id, state, button: btn, time });
        }
    }
}

/// Owned DOM input listener handles for a single canvas.
#[derive(Default)]
pub(crate) struct CanvasInputListeners {
    handles: Vec<Box<dyn Any>>,
    prevent_default_handles: Vec<EventListenerHandle<dyn FnMut(Event)>>,
}

impl CanvasInputListeners {
    pub(crate) fn clear(&mut self) {
        self.handles.clear();
        self.prevent_default_handles.clear();
    }

    /// Attaches or detaches non-passive `touchstart`, `touchend`, and `contextmenu` preventers
    /// so canvases with `prevent_default == false` install zero blocking touch listeners.
    pub(crate) fn sync_prevent_default(&mut self, canvas: &HtmlCanvasElement, prevent_default: bool) {
        if !prevent_default {
            self.prevent_default_handles.clear();
            return;
        }
        if self.handles.is_empty() || !self.prevent_default_handles.is_empty() {
            return;
        }
        for name in ["touchstart", "touchend", "contextmenu"] {
            self.prevent_default_handles.push(EventListenerHandle::new(
                canvas.clone(),
                name,
                Closure::<dyn FnMut(Event)>::new(|e: Event| {
                    e.prevent_default();
                }),
            ));
        }
    }

    pub(crate) fn attach(
        &mut self,
        window: Window,
        document: Document,
        canvas: HtmlCanvasElement,
        has_focus: Rc<Cell<bool>>,
        owned_focus_target: OwnedFocusPredicate,
        prevent_default: Rc<Cell<bool>>,
        core: Weak<RunnerCore>,
        emit: Rc<dyn Fn(WindowEvent)>,
    ) {
        self.clear();
        let mods = Rc::new(Cell::new(ModifiersState::empty()));
        let active_buttons = Rc::new(Cell::new(ButtonsState::empty()));
        let push_ptr = |h: &mut Vec<Box<dyn Any>>, name: &'static str, passive: bool, cb: Closure<dyn FnMut(PointerEvent)>| {
            let handle = if passive {
                EventListenerHandle::new_passive(canvas.clone(), name, cb)
            } else {
                EventListenerHandle::new(canvas.clone(), name, cb)
            };
            h.push(Box::new(handle));
        };

        for (name, enter) in [("pointerover", true), ("pointerout", false)] {
            push_ptr(&mut self.handles, name, true, Closure::new({
                let (mods, core, emit) = (Rc::clone(&mods), core.clone(), Rc::clone(&emit));
                move |e: PointerEvent| {
                    let _batch = begin_batch(&core);
                    let is_touch = is_touch_pointer(&e);
                    sync_mods(pointer_modifiers(&e, is_touch, mods.get()), &mods, emit.as_ref());
                    if !is_touch {
                        let device_id = DeviceId(web_pointer_id(e.pointer_id()));
                        emit(if enter { WindowEvent::CursorEntered { device_id } } else { WindowEvent::CursorLeft { device_id } });
                    }
                }
            }));
        }

        for (name, pressed) in [("pointerdown", true), ("pointerup", false)] {
            push_ptr(&mut self.handles, name, !pressed, Closure::new({
                let (window, canvas, prevent, mods, active_buttons, core, emit) = (
                    window.clone(), canvas.clone(), Rc::clone(&prevent_default),
                    Rc::clone(&mods), Rc::clone(&active_buttons), core.clone(), Rc::clone(&emit),
                );
                move |e: PointerEvent| {
                    if pressed && prevent.get() {
                        e.prevent_default();
                        canvas.focus().ok();
                    }
                    let _batch = begin_batch(&core);
                    let ptype = pointer_type_js(&e);
                    let (is_touch, is_mouse) = with_modifier_atoms(|a| (ptype == a.touch, ptype == a.mouse));
                    sync_mods(pointer_modifiers(&e, is_touch, mods.get()), &mods, emit.as_ref());
                    active_buttons.set(mouse_buttons(&e));
                    let raw_id = e.pointer_id();
                    let id = web_pointer_id(raw_id);
                    let device_id = DeviceId(id);
                    let scale = scale_factor(&window);
                    if is_touch {
                        let pos = mouse_position_in_origin(&e, canvas_origin(&canvas)).to_physical(scale);
                        emit(WindowEvent::Touch(Touch {
                            device_id,
                            phase: if pressed { TouchPhase::Started } else { TouchPhase::Ended },
                            location: pos,
                            force: Some(Force::Normalized(f64::from(e.pressure()))),
                            id,
                        }));
                    } else if let Some(button) = mouse_button(&e) {
                        let pos = mouse_offset_position(&e).to_physical(scale);
                        let time = event_time(&e);
                        emit(WindowEvent::CursorMoved { device_id, position: pos, time });
                        emit(WindowEvent::MouseInput {
                            device_id,
                            state: if pressed { ElementState::Pressed } else { ElementState::Released },
                            button,
                            time,
                        });
                        if pressed && is_mouse {
                            canvas.set_pointer_capture(raw_id).ok();
                        }
                    }
                }
            }));
        }

        push_ptr(&mut self.handles, "pointermove", false, Closure::new({
            let (window, canvas, prevent, mods, active_buttons, core, emit) = (
                window.clone(), canvas.clone(), Rc::clone(&prevent_default),
                Rc::clone(&mods), Rc::clone(&active_buttons), core.clone(), Rc::clone(&emit),
            );
            move |e: PointerEvent| {
                let _batch = begin_batch(&core);
                let is_touch = is_touch_pointer(&e);
                sync_mods(pointer_modifiers(&e, is_touch, mods.get()), &mods, emit.as_ref());
                let scale = scale_factor(&window);
                let id = web_pointer_id(e.pointer_id());
                let device_id = DeviceId(id);
                let next_buttons = mouse_buttons(&e);
                let prev_buttons = active_buttons.replace(next_buttons);
                if let Some(button) = mouse_button(&e) {
                    if prevent.get() {
                        e.prevent_default();
                        canvas.focus().ok();
                    }
                    let pos = mouse_offset_position(&e).to_physical(scale);
                    let time = event_time(&e);
                    let state = if next_buttons.contains(button.into()) { ElementState::Pressed } else { ElementState::Released };
                    emit(WindowEvent::CursorMoved { device_id, position: pos, time });
                    emit(WindowEvent::MouseInput { device_id, state, button, time });
                    emit_chorded_button_diff(prev_buttons, next_buttons, Some(button), device_id, time, emit.as_ref());
                    return;
                }
                if !is_touch {
                    emit_chorded_button_diff(prev_buttons, next_buttons, None, device_id, event_time(&e), emit.as_ref());
                }
                let origin = canvas_origin(&canvas);
                for_each_pointer_move(e, |sample| {
                    let pos = mouse_position_in_origin(&sample, origin).to_physical(scale);
                    if is_touch {
                        emit(WindowEvent::Touch(Touch {
                            device_id, phase: TouchPhase::Moved, location: pos,
                            force: Some(Force::Normalized(f64::from(sample.pressure()))), id,
                        }));
                    } else {
                        emit(WindowEvent::CursorMoved { device_id, position: pos, time: event_time(&sample) });
                    }
                });
            }
        }));

        push_ptr(&mut self.handles, "pointercancel", true, Closure::new({
            let (window, canvas, emit) = (window.clone(), canvas.clone(), Rc::clone(&emit));
            move |e: PointerEvent| {
                if is_touch_pointer(&e) {
                    let id = web_pointer_id(e.pointer_id());
                    let location = mouse_position_in_origin(&e, canvas_origin(&canvas)).to_physical(scale_factor(&window));
                    emit(WindowEvent::Touch(Touch {
                        device_id: DeviceId(id), phase: TouchPhase::Cancelled, location,
                        force: Some(Force::Normalized(f64::from(e.pressure()))), id,
                    }));
                }
            }
        }));

        self.handles.push(Box::new(EventListenerHandle::new(
            canvas.clone(), "wheel",
            Closure::<dyn FnMut(WheelEvent)>::new({
                let (window, prevent, mods, emit) = (window.clone(), Rc::clone(&prevent_default), Rc::clone(&mods), Rc::clone(&emit));
                move |e: WheelEvent| {
                    if prevent.get() { e.prevent_default(); }
                    sync_mods(mouse_modifiers(&e), &mods, emit.as_ref());
                    if let Some(delta) = wheel_delta(&window, &e) {
                        emit(WindowEvent::MouseWheel { device_id: DeviceId::dummy(), delta, phase: TouchPhase::Moved, source: MouseScrollSource::Unknown, inverted: wheel_inverted(&e), momentum: None, may_begin: None, momentum_follows: None, time: event_time(&e) });
                    }
                }
            }),
        )));

        for (name, state) in [("keydown", ElementState::Pressed), ("keyup", ElementState::Released)] {
            self.handles.push(Box::new(EventListenerHandle::new(
                canvas.clone(), name,
                Closure::<dyn FnMut(KeyboardEvent)>::new({
                    let (prevent, mods, emit) = (Rc::clone(&prevent_default), Rc::clone(&mods), Rc::clone(&emit));
                    move |e: KeyboardEvent| {
                        if prevent.get() { e.prevent_default(); }
                        sync_mods(keyboard_modifiers(&e), &mods, emit.as_ref());
                        emit(WindowEvent::KeyboardInput {
                            device_id: DeviceId::dummy(), event: keyboard::build_key_event(&e, state), is_synthetic: false, time: event_time(&e),
                        });
                    }
                }),
            )));
        }

        // focus / blur / focusin / focusout / window blur:
        // keep window focus and held modifiers across handoffs to owned companion DOM elements
        // (such as hidden text inputs, a11y mirrors, or popup menus), and clear tracked modifiers
        // & buttons when focus leaves all owned targets or the browser window blurs.
        let is_owned: Rc<dyn Fn(&EventTarget) -> bool> = {
            let canvas_target: EventTarget = canvas.clone().into();
            Rc::new(move |target: &EventTarget| {
                if *target == canvas_target {
                    return true;
                }
                let pred = owned_focus_target.try_borrow().ok().and_then(|slot| slot.clone());
                pred.is_some_and(|f| f(target))
            })
        };
        let apply_focus: Rc<dyn Fn(WebFocusInput)> = {
            let (has_focus, mods, active_buttons, emit) = (
                Rc::clone(&has_focus), Rc::clone(&mods), Rc::clone(&active_buttons), Rc::clone(&emit),
            );
            Rc::new(move |input: WebFocusInput| match step_web_focus(&has_focus, input) {
                WebFocusAction::Unchanged => {}
                WebFocusAction::Gained => emit(WindowEvent::Focused(true)),
                WebFocusAction::Lost => {
                    active_buttons.set(ButtonsState::empty());
                    sync_mods(ModifiersState::empty(), &mods, emit.as_ref());
                    emit(WindowEvent::Focused(false));
                }
            })
        };
        self.handles.push(Box::new(EventListenerHandle::new(
            canvas.clone(), "focus",
            Closure::<dyn FnMut(FocusEvent)>::new({
                let apply_focus = Rc::clone(&apply_focus);
                move |_: FocusEvent| apply_focus(WebFocusInput::CanvasFocus)
            }),
        )));
        self.handles.push(Box::new(EventListenerHandle::new(
            canvas.clone(), "blur",
            Closure::<dyn FnMut(FocusEvent)>::new({
                let (is_owned, apply_focus) = (Rc::clone(&is_owned), Rc::clone(&apply_focus));
                move |e: FocusEvent| {
                    let related_owned = e.related_target().is_some_and(|t| is_owned(&t));
                    apply_focus(WebFocusInput::CanvasBlur { related_owned });
                }
            }),
        )));
        let shadow = canvas_shadow_root(&canvas, &document);
        let shadow_host = shadow.as_ref().map(|(_, host)| host.clone());
        if let Some((shadow_root, _)) = shadow {
            self.handles.push(Box::new(EventListenerHandle::new(
                shadow_root.clone(), "focusin",
                Closure::<dyn FnMut(FocusEvent)>::new({
                    let (is_owned, apply_focus) = (Rc::clone(&is_owned), Rc::clone(&apply_focus));
                    move |e: FocusEvent| {
                        let target_owned = e.target().is_some_and(|t| is_owned(&t));
                        apply_focus(WebFocusInput::RootFocusIn { target_owned });
                    }
                }),
            )));
            self.handles.push(Box::new(EventListenerHandle::new(
                shadow_root, "focusout",
                Closure::<dyn FnMut(FocusEvent)>::new({
                    let (is_owned, apply_focus) = (Rc::clone(&is_owned), Rc::clone(&apply_focus));
                    move |e: FocusEvent| {
                        let target_owned = e.target().is_some_and(|t| is_owned(&t));
                        let related_owned = e.related_target().is_some_and(|t| is_owned(&t));
                        apply_focus(WebFocusInput::RootFocusOut { target_owned, related_owned });
                    }
                }),
            )));
        }
        self.handles.push(Box::new(EventListenerHandle::new(
            document.clone(), "focusin",
            Closure::<dyn FnMut(FocusEvent)>::new({
                let (is_owned, apply_focus, shadow_host) = (
                    Rc::clone(&is_owned), Rc::clone(&apply_focus), shadow_host.clone(),
                );
                move |e: FocusEvent| {
                    let target = e.target();
                    if shadow_host.is_some() && target == shadow_host {
                        return;
                    }
                    let target_owned = target.is_some_and(|t| is_owned(&t));
                    apply_focus(WebFocusInput::RootFocusIn { target_owned });
                }
            }),
        )));
        self.handles.push(Box::new(EventListenerHandle::new(
            document, "focusout",
            Closure::<dyn FnMut(FocusEvent)>::new({
                let (is_owned, apply_focus) = (Rc::clone(&is_owned), Rc::clone(&apply_focus));
                move |e: FocusEvent| {
                    let target = e.target();
                    if shadow_host.is_some() && target == shadow_host {
                        return;
                    }
                    let target_owned = target.is_some_and(|t| is_owned(&t));
                    let related_owned = e.related_target().is_some_and(|t| {
                        shadow_host.as_ref().is_some_and(|h| *h == t) || is_owned(&t)
                    });
                    apply_focus(WebFocusInput::RootFocusOut { target_owned, related_owned });
                }
            }),
        )));
        self.handles.push(Box::new(EventListenerHandle::new(
            window, "blur",
            Closure::<dyn FnMut(Event)>::new(move |_: Event| apply_focus(WebFocusInput::WindowBlur)),
        )));

        self.sync_prevent_default(&canvas, prevent_default.get());
    }
}

/// Attaches window-wide raw device-event listeners (`pointermove`, `wheel`, `pointerdown/up`,
/// `keydown/keyup`) gated by `active()`.
pub(crate) fn attach_global_device_listeners(
    window: &Window,
    list: &mut Vec<Box<dyn Any>>,
    core: Weak<RunnerCore>,
    active: Rc<dyn Fn() -> bool>,
    emit: Rc<dyn Fn(DeviceId, DeviceEvent)>,
) {
    list.push(Box::new(EventListenerHandle::new_passive(
        window.clone(), "pointermove",
        Closure::<dyn FnMut(PointerEvent)>::new({
            let (win, active, emit) = (window.clone(), Rc::clone(&active), Rc::clone(&emit));
            move |e: PointerEvent| {
                if !active() { return; }
                let _batch = begin_batch(&core);
                let scale = scale_factor(&win);
                let mut delta = MouseDelta::init(&win, &e);
                let device_id = DeviceId(web_pointer_id(e.pointer_id()));
                for_each_pointer_move(e, |sample| {
                    let d = delta.delta(&sample).to_physical::<f64>(scale);
                    if d.x != 0.0 {
                        emit(device_id, DeviceEvent::Motion { axis: 0, value: d.x });
                    }
                    if d.y != 0.0 {
                        emit(device_id, DeviceEvent::Motion { axis: 1, value: d.y });
                    }
                    emit(device_id, DeviceEvent::MouseMotion { delta: (d.x, d.y) });
                });
            }
        }),
    )));
    list.push(Box::new(EventListenerHandle::new(
        window.clone(), "wheel",
        Closure::<dyn FnMut(WheelEvent)>::new({
            let (win, active, emit) = (window.clone(), Rc::clone(&active), Rc::clone(&emit));
            move |e: WheelEvent| {
                if active() && let Some(delta) = wheel_delta(&win, &e) {
                    emit(DeviceId::dummy(), DeviceEvent::MouseWheel { delta });
                }
            }
        }),
    )));
    for (name, state) in [("pointerdown", ElementState::Pressed), ("pointerup", ElementState::Released)] {
        list.push(Box::new(EventListenerHandle::new_passive(
            window.clone(), name,
            Closure::<dyn FnMut(PointerEvent)>::new({
                let (active, emit) = (Rc::clone(&active), Rc::clone(&emit));
                move |e: PointerEvent| {
                    if active() && let Some(btn) = mouse_button(&e) {
                        emit(DeviceId(web_pointer_id(e.pointer_id())), DeviceEvent::Button { button: mouse_button_id(btn), state });
                    }
                }
            }),
        )));
    }
    for (name, state) in [("keydown", ElementState::Pressed), ("keyup", ElementState::Released)] {
        list.push(Box::new(EventListenerHandle::new(
            window.clone(), name,
            Closure::<dyn FnMut(KeyboardEvent)>::new({
                let (active, emit) = (Rc::clone(&active), Rc::clone(&emit));
                move |e: KeyboardEvent| {
                    if active() {
                        emit(DeviceId::dummy(), DeviceEvent::Key(RawKeyEvent { physical_key: keyboard::physical_key(&e.code()), state }));
                    }
                }
            }),
        )));
    }
}