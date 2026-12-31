//! Non-generic driver traits erasing the app state type `S` across `RuntimeCore` and `Measurement`.
//!
//! `Runtime<S>` projects its trailing `S`-dependent fields into `AppRef<'_, S>` or
//! `AppRefMut<'_, S>`, which implement `ViewDriver` and `AppDriver`. Every method on
//! `RuntimeCore` and `Measurement` compiles once in `librune.rlib` instead of being
//! monomorphized per app state type.

use std::any::Any;
use std::marker::PhantomData;
use std::time::Duration;

use rune_core::NetworkStatus;
use rune_core::runtime_pods::clock::ClockChangeKind;
use rune_core::time::SystemTime;
use rune_el::QuitReason;
use rune_el::playground::Request;
use rune_el::runtime_pods::app::CloseResponse;
use rune_el::runtime_pods::quit::{QuitCleanupStatus, QuitKeyEvent, QuitKeyResponse, QuitResponse};

use super::{Cx, El, Ime, KeyEvent, Runtime, Tx, cx, handler_state, handler_state_ref};
#[cfg(any(feature = "devtools", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use super::playground::{FILTER, call, stage_element};
#[doc(hidden)] pub use super::playground::{Moved, Nav, Region};
use crate::states::{States, StatesRef};

/// Non-generic control surface of an attached [`PlaygroundLive<S>`].
///
/// The trait-object casts onto this trait live behind function pointers initialized only inside
/// `Live::new`, so an app that never enables a playground never instantiates the `Live<S>`
/// playground vtable or UI code.
#[doc(hidden)] pub trait PlaygroundDriver {
    fn is_open(&self) -> bool;
    fn check_story(&self, story: &str, variant: Option<&str>) -> Result<(), String>;
    fn window_size_for_stage(&self, stage: (f32, f32)) -> (f32, f32);
    fn reset_for_plan_shot(&mut self, story: &str, variant: Option<&str>) -> Result<(), String>;
    fn is_shortcut(&self, ev: &KeyEvent) -> bool;
    fn request(&mut self, requests: Vec<Request>);
    fn has_pending(&self) -> bool;
    fn pending_swaps_stage(&self) -> bool;
    fn pending_replays_only(&self) -> bool;
    fn polls(&self) -> bool;
    fn poll_stage(&mut self, clock: f64, tx: &mut Tx) -> bool;
    fn take_pressed(&mut self) -> Vec<KeyEvent>;
    fn pressing(&self) -> bool;
    fn set_pressing(&mut self, pressing: bool);
    fn app_time_scale(&self) -> f32;
    fn set_app_time_scale(&mut self, scale: f32);
    fn reset_story_time_scale(&mut self);
    fn take_step(&mut self) -> f64;
    fn region(&self) -> Region;
    fn region_at(&self, x: f32, width: f32) -> Region;
    fn saw_focus(&self, focus: Option<&str>) -> bool;
    fn moved(&mut self, moved: Moved) -> bool;
    fn nav(&self, ev: &KeyEvent, region: Region) -> Nav;
    fn side_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
    fn clear_filter(&mut self) -> bool;
    fn first_shown(&self) -> Option<usize>;
    fn first_match(&self) -> Option<usize>;
    fn take_scene_setup(&mut self) -> Option<crate::SceneSetup>;
}

/// Typed per-app-state control surface of an attached live playground, decoupling
/// `RuntimeHooks<S>` and `Runtime<S>` from the concrete playground module.
#[doc(hidden)] pub trait PlaygroundLive<S: 'static> {
    fn states_ref<'a>(&'a self, app: &'a S) -> StatesRef<'a>;
    fn view(&self, app: &S, view: fn(&S, &mut Cx<S>) -> El, cx: &mut Cx<S>, viewport: (f32, f32)) -> El;
    fn states<'a>(&'a mut self, app: &'a mut S) -> States<'a>;
    fn key_state<'a>(&'a mut self, app: &'a mut S) -> Option<&'a mut S>;
    fn stage_hears(&self, app: &S) -> bool;
    fn driver(&self) -> &dyn PlaygroundDriver;
    fn driver_mut(&mut self) -> &mut dyn PlaygroundDriver;
    fn apply(&mut self, clock: f64, real: &mut S) -> bool;
    fn typing(&self, app: &S) -> bool;
    fn played(&self) -> u64;
    fn open_at(&mut self, name: Option<&str>, variant: Option<&str>) -> Result<(), String>;
    fn require_trigger(&self, key: char) -> Request;
    fn stage_state(&self) -> Option<&dyn std::any::Any>;
    fn stage_env(&self, app: &S, env: super::Env) -> Option<super::Env>;
    fn as_any(&self) -> &dyn std::any::Any;
}

/// Type-erased headless multi-window shared-state driver stored on [`RuntimeHooks<S>`].
///
/// Entrypoints that may re-enter `Runtime<S>` take `self: Box<Self>` and immediately restore the
/// box onto `rt.hooks.shared_windows` before executing, preserving re-entrancy and unwind safety
/// without leaking `crate::app::shared_runtime` into `crate::runtime`.
#[doc(hidden)] pub trait HeadlessSharedDriver<S: 'static>: 'static {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn note_mutated(&mut self);
    fn is_secondary(&self) -> bool;
    fn drain_handle_updates(self: Box<Self>, rt: &mut Runtime<S>);
    fn handle_woken(&self) -> bool;
    fn shared_window_keys(&self) -> Vec<&str>;
    fn focused_window_key<'a>(&'a self, rt: &'a Runtime<S>) -> Option<&'a str>;
    fn with_window(self: Box<Self>, rt: &mut Runtime<S>, key: &str, f: &mut dyn FnMut(&mut Runtime<S>));
    fn request_close_window(self: Box<Self>, rt: &mut Runtime<S>, key: &str) -> bool;
    fn sync_primary_focus(self: Box<Self>, rt: &mut Runtime<S>, focused: bool);
    fn drain_shared_windows(self: Box<Self>, rt: &mut Runtime<S>);
    fn set_network_status_all(self: Box<Self>, rt: &mut Runtime<S>, status: NetworkStatus) -> bool;
    fn set_input_source_all(self: Box<Self>, rt: &mut Runtime<S>, source: crate::InputSource) -> bool;
    fn notify_network_path_change_all(self: Box<Self>, rt: &mut Runtime<S>);
    fn notify_clock_change_all(self: Box<Self>, rt: &mut Runtime<S>, kind: ClockChangeKind);
    fn set_wall_time_all(self: Box<Self>, rt: &mut Runtime<S>, at: SystemTime);
    fn advance_wall_time_all(self: Box<Self>, rt: &mut Runtime<S>, by: Duration);
}

/// Type-erased headless main-window close, quit, and `on_ready` lifecycle driver stored on
/// [`RuntimeHooks<S>`].
#[doc(hidden)] pub trait HeadlessLifecycleDriver<S: 'static>: 'static {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn window_closed(&self) -> bool;
    fn quitted(&self) -> bool;
    fn quit_reason(&self) -> Option<QuitReason>;
    fn quit_cleanup_status(&self) -> QuitCleanupStatus;
    fn has_on_ready(&self) -> bool;
    fn quit_cleanup_deadline(&self) -> Option<f64>;
    fn request_close(self: Box<Self>, rt: &mut Runtime<S>) -> CloseResponse;
    fn request_quit(self: Box<Self>, rt: &mut Runtime<S>, reason: QuitReason) -> QuitResponse;
    fn quit_key(self: Box<Self>, rt: &mut Runtime<S>, event: QuitKeyEvent) -> QuitKeyResponse;
    fn poll_quit_cleanup(self: Box<Self>, rt: &mut Runtime<S>);
    fn run_on_ready(self: Box<Self>, rt: &mut Runtime<S>);
}

/// Read-only access to the app's state and view function, sufficient for `Measurement`,
/// virtual-row collection, drag-out item queries, and pointer coordinate mapping.
#[doc(hidden)] pub trait ViewDriver {
    fn states_ref(&self) -> StatesRef<'_>;
    fn view(&self, cx: cx::CxCore, viewport: (f32, f32)) -> (El, cx::CxCore);
    fn has_panic_fallback(&self) -> bool;
    fn panic_fallback(&self, report: &super::PanicReport, cx: cx::CxCore, viewport: (f32, f32)) -> Option<(El, cx::CxCore)>;
    fn has_pointer_map(&self) -> bool { false }
    fn map_pointer(&self, _window_point: (f32, f32)) -> Option<(f32, f32)> { None }
}

/// Full app-state and hook driver for `RuntimeCore`'s frame, input, and commit pipelines.
#[doc(hidden)] pub trait AppDriver: ViewDriver {
    fn states(&mut self) -> States<'_>;
    fn has_poll(&self) -> bool;
    fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool;
    fn has_on_key(&self) -> bool;
    fn on_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
    fn has_on_key_capture(&self) -> bool;
    fn on_key_capture(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
    fn has_on_key_up_capture(&self) -> bool;
    fn on_key_up_capture(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool;
    fn has_on_focus(&self) -> bool;
    fn on_focus(&mut self, focused: bool, tx: &mut Tx);
    fn has_on_focus_exit(&self) -> bool;
    fn on_focus_exit(&mut self, exit: crate::FocusExit, tx: &mut Tx);
    fn has_on_mods(&self) -> bool;
    fn on_mods(&mut self, mods: crate::Mods, tx: &mut Tx) -> bool;
    fn has_on_visibility(&self) -> bool;
    fn on_visibility(&mut self, visible: bool, tx: &mut Tx);
    fn has_on_url_change(&self) -> bool;
    fn on_url_change(&mut self, url: &str, tx: &mut Tx);
    fn has_on_service_worker_update(&self) -> bool;
    fn on_service_worker_update(&mut self, tx: &mut Tx);
    fn has_on_network_change(&self) -> bool;
    fn on_network_change(&mut self, status: crate::NetworkStatus, tx: &mut Tx);
    fn has_on_input_source_change(&self) -> bool;
    fn on_input_source_change(&mut self, source: crate::InputSource, tx: &mut Tx);
    fn has_on_clock_change(&self) -> bool;
    fn on_clock_change(&mut self, kind: crate::ClockChangeKind, tx: &mut Tx);
    fn has_on_file_drag(&self) -> bool;
    fn on_file_drag(&mut self, active: bool, tx: &mut Tx);
    fn has_on_frame_landed(&self) -> bool;
    fn on_frame_landed(&mut self, landed: crate::FrameLanded, tx: &mut Tx);
    fn has_on_ime(&self) -> bool;
    fn on_ime(&mut self, ev: &Ime, tx: &mut Tx) -> bool;
    fn has_on_magic_tap(&self) -> bool;
    fn on_magic_tap(&mut self, tx: &mut Tx) -> bool;
    fn has_on_back_gesture(&self) -> bool;
    fn on_back_gesture(&mut self, ev: crate::BackGestureEvent, tx: &mut Tx) -> bool;
    fn has_on_shake(&self) -> bool;
    fn on_shake(&mut self, tx: &mut Tx);
    fn has_on_screenshot(&self) -> bool;
    fn on_screenshot(&mut self, tx: &mut Tx);
    fn has_on_field_menu(&self) -> bool;
    fn on_field_menu(&mut self, req: crate::FieldMenuRequest, tx: &mut Tx);
    fn has_on_popup_menu(&self) -> bool;
    fn on_popup_menu(&mut self, req: crate::PopupMenuRequest, tx: &mut Tx);
    #[cfg(not(target_arch = "wasm32"))] fn has_shared_popup_sync(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))] fn shared_popup_op(&mut self, _op: super::api::shared_popup::SharedPopupOp, _tx: &mut Tx) -> super::api::shared_popup::SharedPopupOutcome { Default::default() }
    #[cfg(feature = "hot")]
    fn has_hot_setup(&self) -> bool;
    #[cfg(feature = "hot")]
    fn run_hot_setup(&mut self);
    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    fn poll_hot_slot_in_frame(&mut self) -> HotSlotPoll;
    fn has_on_panic(&self) -> bool;
    fn on_panic(&mut self, report: &super::PanicReport, tx: &mut Tx);
    fn playground(&self) -> Option<&dyn PlaygroundDriver>;
    fn playground_mut(&mut self) -> Option<&mut dyn PlaygroundDriver>;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn playground_apply(&mut self, clock: f64) -> bool;
    fn playground_typing(&self) -> bool;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn playground_played(&self) -> u64;
    /// Records that app state `S` may have been mutated during this driver borrow so any peer
    /// windows sharing `S` mark dirty and wake for the next frame.
    fn notify_state_changed(&mut self) {}
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum HotSlotPoll {
    /// No hot slot attached, no staged cdylib, or swap finished/ignored without requiring restart.
    Continue,
    /// State schema changed (`ReloadOutcome::RestartRequired`): skip re-running stale `setup`
    /// and rebuilding while the host saves `DevState` and restarts cleanly.
    RestartRequired,
}

type OnFileDrag<S> = std::rc::Rc<dyn Fn(&mut S, bool, &mut Tx)>;

/// Maps a logical window point into a logical view point, or `None` when off-plane/occluded.
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub type PointerMap<S> = std::rc::Rc<dyn Fn(&S, (f32, f32)) -> Option<(f32, f32)>>;

/// The non-public `S`-dependent hooks owned by [`super::Runtime<S>`] after the shared prefix.
#[doc(hidden)] pub struct RuntimeHooks<S: 'static> {
    #[doc(hidden)] pub view: fn(&S, &mut Cx<S>) -> El,
    #[doc(hidden)] pub map_pointer: Option<PointerMap<S>>,
    #[doc(hidden)] pub on_focus: Option<fn(&mut S, bool, &mut Tx)>,
    #[doc(hidden)] pub on_focus_exit: Option<fn(&mut S, crate::FocusExit, &mut Tx)>,
    #[doc(hidden)] pub on_key_capture: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_key_up_capture: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_mods: Option<fn(&mut S, crate::Mods, &mut Tx)>,
    #[doc(hidden)] pub on_visibility: Option<fn(&mut S, bool, &mut Tx)>,
    #[doc(hidden)] pub on_url_change: Option<fn(&mut S, &str, &mut Tx)>,
    #[doc(hidden)] pub on_service_worker_update: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_network_change: Option<fn(&mut S, crate::NetworkStatus, &mut Tx)>,
    #[doc(hidden)] pub on_input_source_change: Option<fn(&mut S, crate::InputSource, &mut Tx)>,
    #[doc(hidden)] pub on_clock_change: Option<crate::clock::OnClockChange<S>>,
    #[doc(hidden)] pub on_file_drag: Option<OnFileDrag<S>>,
    #[doc(hidden)] pub on_frame_landed: Option<crate::app::OnFrameLanded<S>>,
    #[doc(hidden)] pub on_ime: Option<fn(&mut S, &Ime, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_magic_tap: Option<fn(&mut S, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_back_gesture: Option<fn(&mut S, crate::BackGestureEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_shake: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_screenshot: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_field_menu: Option<fn(&mut S, crate::FieldMenuRequest, &mut Tx)>,
    #[doc(hidden)] pub on_popup_menu: Option<fn(&mut S, crate::PopupMenuRequest, &mut Tx)>,
    #[cfg(not(target_arch = "wasm32"))] #[doc(hidden)] pub shared_popup_sync: Option<super::api::config::SharedPopupSync<S>>,
    #[doc(hidden)] pub turn_scope: Option<crate::app::TurnScope<S>>,
    #[doc(hidden)] pub turn_scope_open: bool,
    #[cfg(feature = "hot")]
    #[doc(hidden)] pub setup: Option<(fn(&mut S, super::Waker), super::Waker)>,
    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    #[doc(hidden)] pub hot_slot: Option<crate::hot::HotViewSlot<S>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub panic_fallback: Option<std::rc::Rc<dyn Fn(&S, &super::PanicReport, &mut Cx<S>) -> El>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_panic: Option<std::rc::Rc<dyn Fn(&mut S, &super::PanicReport, &mut Tx)>>,
    #[doc(hidden)] pub playground: Option<Box<dyn PlaygroundLive<S>>>,
    #[doc(hidden)] pub shared_windows: Option<Box<dyn HeadlessSharedDriver<S>>>,
    #[doc(hidden)] pub headless_lifecycle: Option<Box<dyn HeadlessLifecycleDriver<S>>>,
}

impl<S: 'static> RuntimeHooks<S> {
    #[doc(hidden)] pub fn new(view: fn(&S, &mut Cx<S>) -> El) -> Self {
        Self {
            view,
            map_pointer: None,
            on_focus: None,
            on_focus_exit: None,
            on_key_capture: None,
            on_key_up_capture: None,
            on_mods: None,
            on_visibility: None,
            on_url_change: None,
            on_service_worker_update: None,
            on_network_change: None,
            on_input_source_change: None,
            on_clock_change: None,
            on_file_drag: None,
            on_frame_landed: None,
            on_ime: None,
            on_magic_tap: None,
            on_back_gesture: None,
            on_shake: None,
            on_screenshot: None,
            on_field_menu: None,
            on_popup_menu: None,
            #[cfg(not(target_arch = "wasm32"))] shared_popup_sync: None,
            turn_scope: None,
            turn_scope_open: false,
            #[cfg(feature = "hot")]
            setup: None,
            #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
            hot_slot: None,
            panic_fallback: None,
            on_panic: None,
            playground: None,
            shared_windows: None,
            headless_lifecycle: None,
        }
    }
}

/// Disjoint shared borrow of `Runtime<S>`'s trailing `S`-dependent fields.
#[doc(hidden)] pub struct AppRef<'a, S: 'static> {
    #[doc(hidden)] pub state: &'a S,
    #[doc(hidden)] pub hooks: &'a RuntimeHooks<S>,
}

/// Disjoint mutable borrow of `Runtime<S>`'s trailing `S`-dependent fields.
#[doc(hidden)] pub struct AppRefMut<'a, S: 'static> {
    #[doc(hidden)] pub state: &'a mut S,
    #[doc(hidden)] pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub hooks: &'a mut RuntimeHooks<S>,
    #[doc(hidden)] pub state_mutated: Option<&'a mut bool>,
}

impl<'a, S: 'static> AppRef<'a, S> {
    fn states_ref_inner(self) -> StatesRef<'a> {
        match self.hooks.playground.as_deref() {
            Some(playground) => playground.states_ref(self.state),
            None => StatesRef::one(handler_state_ref(self.state)),
        }
    }

    fn view_inner(self, cx: cx::CxCore, viewport: (f32, f32)) -> (El, cx::CxCore) {
        let mut cx = Cx { core: cx, _s: PhantomData };
        #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
        if let Some(slot) = &self.hooks.hot_slot {
            let originals = crate::runtime::tooling_hooks::hot_originals_only();
            let root = match self.hooks.playground.as_deref() {
                Some(playground) => {
                    let view = if originals { slot.fallback_table().view } else { slot.table().view };
                    playground.view(self.state, view, &mut cx, viewport)
                }
                None if originals => (slot.fallback_table().view)(self.state, &mut cx),
                None => slot.view(self.state, &mut cx),
            };
            return (root, cx.core);
        }
        let root = match self.hooks.playground.as_deref() {
            Some(playground) => playground.view(self.state, self.hooks.view, &mut cx, viewport),
            None => super::playground::call(self.hooks.view, self.state, &mut cx),
        };
        (root, cx.core)
    }
}

impl<'a, S: 'static> AppRef<'a, S> {
    fn panic_fallback_inner(self, report: &super::PanicReport, cx: cx::CxCore) -> Option<(El, cx::CxCore)> {
        let fallback = self.hooks.panic_fallback.as_deref()?;
        let mut cx = Cx { core: cx, _s: PhantomData };
        let root = fallback(self.state, report, &mut cx);
        Some((root, cx.core))
    }
}

impl<S: 'static> ViewDriver for AppRef<'_, S> {
    fn states_ref(&self) -> StatesRef<'_> {
        AppRef { state: self.state, hooks: self.hooks }.states_ref_inner()
    }

    fn view(&self, cx: cx::CxCore, viewport: (f32, f32)) -> (El, cx::CxCore) {
        AppRef { state: self.state, hooks: self.hooks }.view_inner(cx, viewport)
    }

    fn has_panic_fallback(&self) -> bool {
        self.hooks.panic_fallback.is_some()
    }

    fn panic_fallback(&self, report: &super::PanicReport, cx: cx::CxCore, _viewport: (f32, f32)) -> Option<(El, cx::CxCore)> {
        AppRef { state: self.state, hooks: self.hooks }.panic_fallback_inner(report, cx)
    }

    fn has_pointer_map(&self) -> bool {
        self.hooks.map_pointer.is_some()
    }

    fn map_pointer(&self, window_point: (f32, f32)) -> Option<(f32, f32)> {
        let f = self.hooks.map_pointer.as_deref()?;
        f(self.state, window_point)
    }
}

impl<S: 'static> ViewDriver for AppRefMut<'_, S> {
    fn states_ref(&self) -> StatesRef<'_> {
        AppRef { state: self.state, hooks: self.hooks }.states_ref_inner()
    }

    fn view(&self, cx: cx::CxCore, viewport: (f32, f32)) -> (El, cx::CxCore) {
        AppRef { state: self.state, hooks: self.hooks }.view_inner(cx, viewport)
    }

    fn has_panic_fallback(&self) -> bool {
        self.hooks.panic_fallback.is_some()
    }

    fn panic_fallback(&self, report: &super::PanicReport, cx: cx::CxCore, _viewport: (f32, f32)) -> Option<(El, cx::CxCore)> {
        AppRef { state: self.state, hooks: self.hooks }.panic_fallback_inner(report, cx)
    }

    fn has_pointer_map(&self) -> bool {
        self.hooks.map_pointer.is_some()
    }

    fn map_pointer(&self, window_point: (f32, f32)) -> Option<(f32, f32)> {
        let f = self.hooks.map_pointer.as_deref()?;
        f(self.state, window_point)
    }
}

impl<S: 'static> AppDriver for AppRefMut<'_, S> {
    fn states(&mut self) -> States<'_> {
        match &mut self.hooks.playground {
            Some(playground) => playground.states(self.state),
            None => States::one(handler_state(self.state)),
        }
    }

    fn has_poll(&self) -> bool {
        #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
        if self
            .hooks
            .hot_slot
            .as_ref()
            .is_some_and(crate::hot::HotViewSlot::has_poll)
        {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))] if self.hooks.shared_popup_sync.is_some() { return true; }
        self.poll.is_some()
    }

    fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
        if let Some(slot) = &self.hooks.hot_slot
            && slot.has_poll()
        {
            return slot.poll(self.state, clock, tx);
        }
        let Some(poll) = self.poll else { return false };
        app_call!(poll, self.state, clock, tx)
    }

    fn has_on_key(&self) -> bool {
        #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
        if self
            .hooks
            .hot_slot
            .as_ref()
            .is_some_and(crate::hot::HotViewSlot::has_on_key)
        {
            return true;
        }
        self.on_key.is_some()
    }

    fn on_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        in_handler_phase(&mut || {
            #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
            if let Some(slot) = &self.hooks.hot_slot && slot.has_on_key() {
                return key_state(self.hooks.playground.as_deref_mut(), self.state)
                    .is_some_and(|s| slot.on_key(s, ev.clone(), &mut *tx));
            }
            let Some(f) = self.on_key else { return false };
            key_state(self.hooks.playground.as_deref_mut(), self.state)
                .is_some_and(|s| app_call!(f, s, ev, &mut *tx))
        })
    }

    fn has_on_key_capture(&self) -> bool {
        self.hooks.on_key_capture.is_some()
    }

    fn on_key_capture(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(f) = self.hooks.on_key_capture else { return false };
        in_handler_phase(&mut || {
            key_state(self.hooks.playground.as_deref_mut(), self.state)
                .is_some_and(|s| app_call!(f, s, ev, &mut *tx))
        })
    }

    fn has_on_key_up_capture(&self) -> bool {
        self.hooks.on_key_up_capture.is_some()
    }

    fn on_key_up_capture(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(f) = self.hooks.on_key_up_capture else { return false };
        in_handler_phase(&mut || {
            key_state(self.hooks.playground.as_deref_mut(), self.state)
                .is_some_and(|s| app_call!(f, s, ev, &mut *tx))
        })
    }

    fn has_on_focus(&self) -> bool {
        self.hooks.on_focus.is_some()
    }

    fn on_focus(&mut self, focused: bool, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_focus {
            in_handler_phase(&mut || { app_call!(f, &mut *self.state, focused, &mut *tx); false });
        }
    }

    fn has_on_focus_exit(&self) -> bool {
        self.hooks.on_focus_exit.is_some()
    }

    fn on_focus_exit(&mut self, exit: crate::FocusExit, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_focus_exit {
            app_call!(f, self.state, exit, tx);
        }
    }

    fn has_on_mods(&self) -> bool {
        self.hooks.on_mods.is_some()
    }

    fn on_mods(&mut self, mods: crate::Mods, tx: &mut Tx) -> bool {
        let Some(f) = self.hooks.on_mods else { return false };
        in_handler_phase(&mut || {
            let Some(state) = key_state(self.hooks.playground.as_deref_mut(), self.state) else { return false };
            app_call!(f, state, mods, &mut *tx);
            true
        })
    }

    fn has_on_visibility(&self) -> bool {
        self.hooks.on_visibility.is_some()
    }

    fn on_visibility(&mut self, visible: bool, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_visibility {
            in_handler_phase(&mut || { app_call!(f, &mut *self.state, visible, &mut *tx); false });
        }
    }

    fn has_on_url_change(&self) -> bool {
        self.hooks.on_url_change.is_some()
    }

    fn on_url_change(&mut self, url: &str, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_url_change {
            app_call!(f, self.state, url, tx);
        }
    }

    fn has_on_service_worker_update(&self) -> bool {
        self.hooks.on_service_worker_update.is_some()
    }

    fn on_service_worker_update(&mut self, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_service_worker_update {
            app_call!(f, self.state, tx);
        }
    }

    fn has_on_network_change(&self) -> bool {
        self.hooks.on_network_change.is_some()
    }

    fn on_network_change(&mut self, status: crate::NetworkStatus, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_network_change {
            app_call!(f, self.state, status, tx);
        }
    }

    fn has_on_input_source_change(&self) -> bool {
        self.hooks.on_input_source_change.is_some()
    }

    fn on_input_source_change(&mut self, source: crate::InputSource, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_input_source_change {
            app_call!(f, self.state, source, tx);
        }
    }

    fn has_on_clock_change(&self) -> bool {
        self.hooks.on_clock_change.is_some()
    }

    fn on_clock_change(&mut self, kind: crate::ClockChangeKind, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_clock_change {
            app_call!(f, self.state, kind, tx);
        }
    }

    fn has_on_file_drag(&self) -> bool {
        self.hooks.on_file_drag.is_some()
    }

    fn on_file_drag(&mut self, active: bool, tx: &mut Tx) {
        if let Some(f) = &self.hooks.on_file_drag {
            f(self.state, active, tx);
        }
    }

    fn has_on_frame_landed(&self) -> bool {
        self.hooks.on_frame_landed.is_some()
    }

    fn on_frame_landed(&mut self, landed: crate::FrameLanded, tx: &mut Tx) {
        if let Some(f) = &self.hooks.on_frame_landed {
            f(self.state, landed, tx);
        }
    }

    fn has_on_ime(&self) -> bool {
        self.hooks.on_ime.is_some()
    }

    fn on_ime(&mut self, ev: &Ime, tx: &mut Tx) -> bool {
        let Some(f) = self.hooks.on_ime else { return false };
        in_handler_phase(&mut || {
            if self.hooks.playground.as_deref().is_some_and(|p| !p.stage_hears(self.state)) {
                return false;
            }
            key_state(self.hooks.playground.as_deref_mut(), self.state).is_some_and(|s| {
                let taken = app_call!(f, s, ev, &mut *tx);
                Tx::took(taken, &mut *tx)
            })
        })
    }

    fn has_on_magic_tap(&self) -> bool { self.hooks.on_magic_tap.is_some() }

    fn on_magic_tap(&mut self, tx: &mut Tx) -> bool {
        let Some(f) = self.hooks.on_magic_tap else { return false };
        key_state(self.hooks.playground.as_deref_mut(), self.state)
            .is_some_and(|s| Tx::took(app_call!(f, s, tx), tx))
    }

    fn has_on_back_gesture(&self) -> bool {
        self.hooks.on_back_gesture.is_some()
    }

    fn on_back_gesture(&mut self, ev: crate::BackGestureEvent, tx: &mut Tx) -> bool {
        let Some(f) = self.hooks.on_back_gesture else { return false };
        key_state(self.hooks.playground.as_deref_mut(), self.state)
            .is_some_and(|s| Tx::took(app_call!(f, s, ev, tx), tx))
    }
    fn has_on_shake(&self) -> bool { self.hooks.on_shake.is_some() }
    fn on_shake(&mut self, tx: &mut Tx) { if let Some(f) = self.hooks.on_shake { app_call!(f, self.state, tx); } }
    fn has_on_screenshot(&self) -> bool { self.hooks.on_screenshot.is_some() }
    fn on_screenshot(&mut self, tx: &mut Tx) { if let Some(f) = self.hooks.on_screenshot { app_call!(f, self.state, tx); } }

    fn has_on_field_menu(&self) -> bool { self.hooks.on_field_menu.is_some() }
    fn on_field_menu(&mut self, req: crate::FieldMenuRequest, tx: &mut Tx) { if let Some(f) = self.hooks.on_field_menu { app_call!(f, self.state, req, tx); } }
    fn has_on_popup_menu(&self) -> bool { self.hooks.on_popup_menu.is_some() }
    fn on_popup_menu(&mut self, req: crate::PopupMenuRequest, tx: &mut Tx) { if let Some(f) = self.hooks.on_popup_menu { app_call!(f, self.state, req, tx); } }
    #[cfg(not(target_arch = "wasm32"))]
    fn has_shared_popup_sync(&self) -> bool { self.hooks.shared_popup_sync.is_some() }
    #[cfg(not(target_arch = "wasm32"))]
    fn shared_popup_op(&mut self, op: super::api::shared_popup::SharedPopupOp, tx: &mut Tx) -> super::api::shared_popup::SharedPopupOutcome {
        let Some(f) = self.hooks.shared_popup_sync.clone() else { return Default::default() };
        f(self.state, op, tx)
    }

    #[cfg(feature = "hot")]
    fn has_hot_setup(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self
            .hooks
            .hot_slot
            .as_ref()
            .is_some_and(crate::hot::HotViewSlot::has_setup)
        {
            return true;
        }
        self.hooks.setup.is_some()
    }

    #[cfg(feature = "hot")]
    fn run_hot_setup(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(slot) = &self.hooks.hot_slot && slot.has_setup() {
            let waker = resolve_setup_waker(slot.setup_waker(), self.hooks.setup.as_ref().map(|(_, w)| w));
            slot.setup(self.state, waker);
            return;
        }
        if let Some((f, waker)) = &self.hooks.setup {
            crate::hot::patched_or_original!("setup", *f, self.state, waker.clone());
        }
    }

    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    #[allow(unsafe_code)]
    fn poll_hot_slot_in_frame(&mut self) -> HotSlotPoll {
        let Some(slot) = self.hooks.hot_slot.as_mut() else { return HotSlotPoll::Continue };
        // SAFETY: caller upheld `Runtime::set_hot_view_slot`'s `unsafe` contract (trusted staged
        // `cdylib`s matching `S` and valid descriptor/entry symbols); `HotViewSlot` additionally
        // validates `HotAbiDescriptor` before resolving or calling any Rust entry symbol.
        map_hot_slot_poll(unsafe { slot.poll_staged_in_frame() })
    }

    fn has_on_panic(&self) -> bool {
        self.hooks.on_panic.is_some()
    }

    fn on_panic(&mut self, report: &super::PanicReport, tx: &mut Tx) {
        if let Some(f) = self.hooks.on_panic.clone() {
            f(self.state, report, tx);
        }
    }

    fn playground(&self) -> Option<&dyn PlaygroundDriver> {
        self.hooks.playground.as_deref().map(|p| p.driver())
    }

    fn playground_mut(&mut self) -> Option<&mut dyn PlaygroundDriver> {
        self.hooks.playground.as_deref_mut().map(|p| p.driver_mut())
    }

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn playground_apply(&mut self, clock: f64) -> bool {
        self.hooks.playground.as_deref_mut().is_some_and(|p| p.apply(clock, self.state))
    }

    fn playground_typing(&self) -> bool {
        self.hooks.playground.as_deref().is_some_and(|p| p.typing(self.state))
    }

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn playground_played(&self) -> u64 {
        match self.hooks.playground.as_deref() {
            Some(p) => p.played(),
            None => 0,
        }
    }

    fn notify_state_changed(&mut self) {
        if let Some(flag) = self.state_mutated.as_deref_mut() {
            *flag = true;
        }
        if let Some(shared) = self.hooks.shared_windows.as_deref_mut() {
            shared.note_mutated();
        }
    }
}

#[inline(never)]
fn in_handler_phase(run: &mut dyn FnMut() -> bool) -> bool {
    let _wd = crate::runtime::watchdog::enter_phase(crate::runtime::watchdog::UiPhase::Handler);
    run()
}

#[inline]
fn key_state<'a, S: 'static>(
    playground: Option<&'a mut (dyn PlaygroundLive<S> + 'static)>,
    state: &'a mut S,
) -> Option<&'a mut S> {
    match playground {
        Some(playground) => playground.key_state(state),
        None => Some(state),
    }
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[inline(never)]
fn resolve_setup_waker(
    slot_waker: Option<super::Waker>,
    hook_waker: Option<&super::Waker>,
) -> super::Waker {
    slot_waker.or_else(|| hook_waker.cloned()).unwrap_or_else(|| std::sync::Arc::new(|| {}))
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[inline(never)]
fn map_hot_slot_poll(
    result: Option<Result<crate::hot::ReloadOutcome, crate::hot::HotLibraryError>>,
) -> HotSlotPoll {
    let Some(result) = result else { return HotSlotPoll::Continue };
    match result {
        Ok(crate::hot::ReloadOutcome::InPlace { .. }) => HotSlotPoll::Continue,
        Ok(crate::hot::ReloadOutcome::RestartRequired { generation, previous_schema, new_schema }) => {
            eprintln!("rune-hot: state schema changed on gen-{generation} ({previous_schema:#x} -> {new_schema:#x}); requesting clean restart");
            HotSlotPoll::RestartRequired
        }
        Ok(crate::hot::ReloadOutcome::AbiMismatch { generation, mismatch }) => {
            eprintln!("rune-hot: rejected cdylib gen-{generation} due to ABI mismatch: {mismatch:?}");
            HotSlotPoll::Continue
        }
        Ok(crate::hot::ReloadOutcome::Panicked { generation }) => {
            eprintln!("rune-hot: cdylib gen-{generation} panicked while loading view table; keeping previous generation");
            HotSlotPoll::Continue
        }
        Err(err) => {
            eprintln!("rune-hot: failed to load staged cdylib: {err}");
            HotSlotPoll::Continue
        }
    }
}
