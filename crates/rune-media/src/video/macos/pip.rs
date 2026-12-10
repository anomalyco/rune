//! Native macOS Picture-in-Picture (`AVPictureInPictureController` via `AVKit`) backed by the
//! clip's existing `AVPlayer`.
//!
//! `AVKit` is linked as a system framework and messaged through `objc2` runtime class lookup so
//! no additional Objective-C binding crate is required.

#![allow(unsafe_code)]

mod commands;
mod host;
mod sync;

use commands::run_effects;
pub(super) use commands::attach_to_objects;
pub(in crate::video) use commands::{
    can_enter_picture_in_picture, exit_picture_in_picture, is_picture_in_picture,
    request_picture_in_picture,
};

pub(super) use super::pip_state::PipSlot;
use super::pip_state::{PipEffect, PipEvent, layer_bounds};
use crate::video::Shared;
use block2::Block;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_av_foundation::{AVPlayer, AVPlayerItemVideoOutput};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;
use rune_core::machine::Effects;
use rune_core::main_queue::on_main;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

#[link(name = "AVKit", kind = "framework")]
unsafe extern "C" {}

/// Unique sentinel address identifying our `pictureInPicturePossible` KVO observation.
static KVO_CONTEXT: u8 = 0;

/// Unique sentinel address identifying our `AVPlayer.timeControlStatus` KVO observation.
static PLAYER_KVO_CONTEXT: u8 = 0;

fn kvo_context() -> *mut c_void {
    (&raw const KVO_CONTEXT).cast_mut().cast()
}

fn player_kvo_context() -> *mut c_void {
    (&raw const PLAYER_KVO_CONTEXT).cast_mut().cast()
}

pub(super) struct PipDelegateIvars {
    clip: Weak<Shared>,
    slot: Arc<PipSlot>,
    alive: Arc<AtomicBool>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `PipDelegate` has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneMacPipDelegate"]
    #[ivars = PipDelegateIvars]
    pub(super) struct PipDelegate;

    impl PipDelegate {
        #[unsafe(method(pictureInPictureControllerDidStartPictureInPicture:))]
        fn did_start(&self, _controller: *mut AnyObject) {
            self.run_caught(|clip, slot| {
                let effects = slot.step(PipEvent::DidStart);
                run_effects(clip, None, effects, true);
            });
        }

        #[unsafe(method(pictureInPictureControllerWillStopPictureInPicture:))]
        fn will_stop(&self, _controller: *mut AnyObject) {
            self.run_caught(|clip, slot| {
                let effects = slot.step(PipEvent::WillStop);
                run_effects(clip, None, effects, true);
            });
        }

        #[unsafe(method(pictureInPictureControllerDidStopPictureInPicture:))]
        fn did_stop(&self, controller: *mut AnyObject) {
            self.run_caught(|clip, slot| {
                // SAFETY: AVKit passes the live `AVPictureInPictureController` (or null).
                let possible = unsafe { read_possible_ptr(controller) };
                let effects = slot.step(PipEvent::DidStop { possible });
                run_effects(clip, None, effects, true);
            });
        }

        #[unsafe(method(pictureInPictureController:failedToStartPictureInPictureWithError:))]
        fn failed_to_start(&self, controller: *mut AnyObject, _error: *mut AnyObject) {
            self.run_caught(|clip, slot| {
                // SAFETY: AVKit passes the live `AVPictureInPictureController` (or null).
                let possible = unsafe { read_possible_ptr(controller) };
                let effects = slot.step(PipEvent::FailedToStart { possible });
                run_effects(clip, None, effects, true);
            });
        }

        #[unsafe(method(pictureInPictureController:restoreUserInterfaceForPictureInPictureStopWithCompletionHandler:))]
        fn restore_ui(
            &self,
            _controller: *mut AnyObject,
            completion_handler: *mut Block<dyn Fn(Bool)>,
        ) {
            self.run_caught(|clip, slot| {
                let effects = slot.step(PipEvent::RestoreUi);
                run_effects(clip, None, effects, true);
            });
            if !completion_handler.is_null() {
                // SAFETY: AVKit passes a valid Objective-C completion block (`void (^)(BOOL)`).
                // Invoking it unconditionally after `run_caught` ensures macOS never hangs.
                unsafe { (*completion_handler).call((Bool::YES,)) };
            }
        }

        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            _key_path: *mut AnyObject,
            object: *mut AnyObject,
            _change: *mut AnyObject,
            context: *mut c_void,
        ) {
            if context == kvo_context() {
                self.run_caught(|clip, slot| {
                    // SAFETY: `object` is our observed `AVPictureInPictureController` matching `kvo_context()`.
                    let possible = unsafe { read_possible_ptr(object) };
                    let effects = slot.step(PipEvent::PossibleChanged(possible));
                    run_effects(clip, None, effects, true);
                });
            } else if context == player_kvo_context() {
                self.run_caught(|clip, slot| {
                    if !slot.is_active() {
                        return;
                    }
                    // Hop to `on_main` because `Av::set_rate`/`seek_to` can fire `AVPlayer` KVO
                    // synchronously while holding `shared.native`.
                    let weak = Arc::downgrade(clip);
                    on_main(move || {
                        if let Some(clip) = weak.upgrade() {
                            sync::sync_pip_playback(&clip, true);
                        }
                    });
                });
            }
        }
    }
);

impl PipDelegate {
    fn run_caught(&self, f: impl FnOnce(&Arc<Shared>, &Arc<PipSlot>)) {
        let ivars = self.ivars();
        if !ivars.alive.load(Ordering::Acquire) {
            return;
        }
        let Some(clip) = ivars.clip.upgrade() else { return };
        let slot = Arc::clone(&ivars.slot);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || f(&clip, &slot))) {
            Ok(()) | Err(_) => {}
        }
    }
}

/// Retained snapshot used to dispatch controller commands after releasing clip mutexes.
struct ControllerHandle {
    controller: Retained<AnyObject>,
    alive: Arc<AtomicBool>,
    slot: Arc<PipSlot>,
    epoch: u64,
}

/// Owned `AVPictureInPictureController`, backing `AVPlayerLayer`, optional anchor `NSView` giving
/// AVKit a live `sourceWindow`, and Objective-C delegate. Main thread only.
pub(super) struct PipController {
    controller: Retained<AnyObject>,
    player: Retained<AVPlayer>,
    layer: Retained<AnyObject>,
    host_view: Option<Retained<AnyObject>>,
    delegate: Retained<PipDelegate>,
    alive: Arc<AtomicBool>,
    slot: Arc<PipSlot>,
    key_path: Retained<NSString>,
    time_control_key_path: Retained<NSString>,
}

impl PipController {
    fn attach(
        shared: &Arc<Shared>,
        slot: &Arc<PipSlot>,
        player: &Retained<AVPlayer>,
        output: Option<&AVPlayerItemVideoOutput>,
        size: Option<(u32, u32)>,
        mtm: MainThreadMarker,
    ) -> Option<(Self, Effects<PipEffect>)> {
        let ctrl_cls = supported_controller_class()?;
        let layer_cls = AnyClass::get(c"AVPlayerLayer")?;
        let player_ref: &AVPlayer = player;
        let player_ptr: *const AnyObject = (player_ref as *const AVPlayer).cast();
        // SAFETY: `layer_cls` is `AVPlayerLayer` and `player_ptr` points to a live `AVPlayer`.
        let layer: Option<Retained<AnyObject>> =
            unsafe { msg_send![layer_cls, playerLayerWithPlayer: player_ptr] };
        let layer = layer?;
        set_layer_bounds(&layer, size);
        let host_view = host::attach_host_view(&layer, mtm);

        if let Some(output) = output {
            // Allow `AVPlayerLayer` / `AVPictureInPictureController` to receive rendered frames
            // while `AVPlayerItemVideoOutput` continues delivering inline pixel buffers.
            // SAFETY: `output` is a live `AVPlayerItemVideoOutput` on the main thread.
            unsafe { output.setSuppressesPlayerRendering(false) };
        }
        let Some(controller) = create_controller(ctrl_cls, &layer) else {
            if let Some(output) = output {
                // SAFETY: `output` is a live `AVPlayerItemVideoOutput` on the main thread.
                unsafe { output.setSuppressesPlayerRendering(true) };
            }
            host::detach_layer_and_host(&layer, host_view.as_deref());
            return None;
        };

        let alive = Arc::new(AtomicBool::new(true));
        let ivars = PipDelegateIvars {
            clip: Arc::downgrade(shared),
            slot: Arc::clone(slot),
            alive: Arc::clone(&alive),
        };
        // SAFETY: `init` is `NSObject`'s designated initializer on a freshly allocated `PipDelegate`.
        let delegate: Retained<PipDelegate> =
            unsafe { msg_send![super(mtm.alloc::<PipDelegate>().set_ivars(ivars)), init] };
        let key_path = NSString::from_str("pictureInPicturePossible");
        let time_control_key_path = NSString::from_str("timeControlStatus");
        // SAFETY: `controller`, `player_ref`, and `delegate` are live main-thread objects;
        // `teardown_inner` removes both exact KVO observations and clears `delegate` before drop.
        let possible = unsafe {
            let _: () = msg_send![&*controller, setDelegate: &*delegate];
            let _: () = msg_send![
                &*controller,
                addObserver: &*delegate,
                forKeyPath: &*key_path,
                options: 0usize,
                context: kvo_context()
            ];
            let _: () = msg_send![
                player_ref,
                addObserver: &*delegate,
                forKeyPath: &*time_control_key_path,
                options: 0usize,
                context: player_kvo_context()
            ];
            let possible: Bool = msg_send![&*controller, isPictureInPicturePossible];
            possible.as_bool()
        };
        let effects = slot.step(PipEvent::Attached { possible });
        Some((
            Self {
                controller,
                player: player.clone(),
                layer,
                host_view,
                delegate,
                alive,
                slot: Arc::clone(slot),
                key_path,
                time_control_key_path,
            },
            effects,
        ))
    }

    fn handle(&self) -> ControllerHandle {
        ControllerHandle {
            controller: self.controller.clone(),
            alive: Arc::clone(&self.alive),
            slot: Arc::clone(&self.slot),
            epoch: self.slot.stop_epoch(),
        }
    }

    fn same_instance(&self, expected_alive: &Arc<AtomicBool>) -> bool {
        Arc::ptr_eq(&self.alive, expected_alive)
    }

    fn ensure_host_window(&mut self, mtm: MainThreadMarker) {
        host::ensure_host_window(&mut self.host_view, &self.layer, self.slot.is_active(), mtm);
    }

    pub(super) fn update_bounds(&self, size: Option<(u32, u32)>) {
        if !self.slot.is_active()
            && let Some((w, h)) = size
            && w >= 1
            && h >= 1
        {
            set_layer_bounds(&self.layer, Some((w, h)));
        }
    }

    fn read_possible(&self) -> bool {
        // SAFETY: `controller` is a live `AVPictureInPictureController` on the main thread.
        let possible: Bool = unsafe { msg_send![&*self.controller, isPictureInPicturePossible] };
        possible.as_bool()
    }

    fn read_active(&self) -> bool {
        // SAFETY: `controller` is a live `AVPictureInPictureController` on the main thread.
        let active: Bool = unsafe { msg_send![&*self.controller, isPictureInPictureActive] };
        active.as_bool()
    }

    /// Detaches KVO and delegate, stops PiP if active, clears `AVPlayerLayer.player`, and removes
    /// the anchor `NSView`. Main thread only; idempotent across explicit teardown and `Drop`.
    pub(super) fn teardown(mut self) {
        self.teardown_inner();
    }

    fn teardown_inner(&mut self) {
        if !self.alive.swap(false, Ordering::AcqRel) {
            return;
        }
        // SAFETY: main-thread teardown; both KVO observers and `delegate` were installed in
        // `attach`, and `delegate` is cleared before `stopPictureInPicture` so no callback fires.
        unsafe {
            let _: () = msg_send![
                &*self.controller,
                removeObserver: &*self.delegate,
                forKeyPath: &*self.key_path,
                context: kvo_context()
            ];
            let _: () = msg_send![
                &*self.player,
                removeObserver: &*self.delegate,
                forKeyPath: &*self.time_control_key_path,
                context: player_kvo_context()
            ];
            let _: () = msg_send![&*self.controller, setDelegate: std::ptr::null::<AnyObject>()];
            let active: Bool = msg_send![&*self.controller, isPictureInPictureActive];
            if active.as_bool() {
                let _: () = msg_send![&*self.controller, stopPictureInPicture];
            }
            let _: () = msg_send![&*self.layer, setPlayer: std::ptr::null::<AnyObject>()];
        }
        host::detach_layer_and_host(&self.layer, self.host_view.take().as_deref());
        drop(self.slot.step(PipEvent::Detached));
    }
}

impl Drop for PipController {
    fn drop(&mut self) {
        self.teardown_inner();
    }
}

fn supported_controller_class() -> Option<&'static AnyClass> {
    let cls = AnyClass::get(c"AVPictureInPictureController")?;
    // SAFETY: `cls` is the `AVPictureInPictureController` class object from `AVKit`.
    let responds: Bool =
        unsafe { msg_send![cls, respondsToSelector: sel!(isPictureInPictureSupported)] };
    if !responds.as_bool() {
        return None;
    }
    // SAFETY: selector support was checked immediately above.
    let supported: Bool = unsafe { msg_send![cls, isPictureInPictureSupported] };
    supported.as_bool().then_some(cls)
}

fn is_supported() -> bool {
    supported_controller_class().is_some()
}

fn set_layer_bounds(layer: &AnyObject, size: Option<(u32, u32)>) {
    let (w, h) = layer_bounds(size);
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
    // SAFETY: `layer` is a live `AVPlayerLayer` (`CALayer` subclass) on the main thread.
    unsafe {
        let _: () = msg_send![layer, setBounds: rect];
    }
}

fn create_controller(ctrl_cls: &AnyClass, layer: &AnyObject) -> Option<Retained<AnyObject>> {
    if let Some(src_cls) = AnyClass::get(c"AVPictureInPictureControllerContentSource") {
        // SAFETY: `src_cls` and `ctrl_cls` are AVKit classes; `instancesRespondToSelector:` is standard.
        let (src_ok, ctrl_ok): (Bool, Bool) = unsafe {
            (
                msg_send![src_cls, instancesRespondToSelector: sel!(initWithPlayerLayer:)],
                msg_send![ctrl_cls, instancesRespondToSelector: sel!(initWithContentSource:)],
            )
        };
        if src_ok.as_bool() && ctrl_ok.as_bool() {
            // SAFETY: `layer` is a live `AVPlayerLayer`; both initializers were verified above
            // and return nullable +1 retained instances.
            unsafe {
                let src_alloc: Allocated<AnyObject> = msg_send![src_cls, alloc];
                let source: Option<Retained<AnyObject>> =
                    msg_send![src_alloc, initWithPlayerLayer: layer];
                if let Some(source) = source {
                    let ctrl_alloc: Allocated<AnyObject> = msg_send![ctrl_cls, alloc];
                    let ctrl: Option<Retained<AnyObject>> =
                        msg_send![ctrl_alloc, initWithContentSource: &*source];
                    if ctrl.is_some() {
                        return ctrl;
                    }
                }
            }
        }
    }
    // SAFETY: `ctrl_cls` is `AVPictureInPictureController`.
    let legacy_ok: Bool =
        unsafe { msg_send![ctrl_cls, instancesRespondToSelector: sel!(initWithPlayerLayer:)] };
    if !legacy_ok.as_bool() {
        return None;
    }
    // SAFETY: `layer` is a live `AVPlayerLayer`; `initWithPlayerLayer:` returns a nullable +1 ref.
    unsafe {
        let alloc: Allocated<AnyObject> = msg_send![ctrl_cls, alloc];
        msg_send![alloc, initWithPlayerLayer: layer]
    }
}

/// # Safety
/// `ptr` must be null or a live `AVPictureInPictureController` accessed on the main thread.
unsafe fn read_possible_ptr(ptr: *mut AnyObject) -> bool {
    if ptr.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `ptr` is a live `AVPictureInPictureController` on the main thread.
    let possible: Bool = unsafe { msg_send![ptr, isPictureInPicturePossible] };
    possible.as_bool()
}

#[cfg(test)]
pub(super) fn delegate_class() -> &'static AnyClass {
    <PipDelegate as objc2::ClassType>::class()
}

#[cfg(test)]
pub(super) fn kvo_contexts_distinct() -> bool {
    kvo_context() != player_kvo_context()
}

#[cfg(test)]
pub(super) fn nsapp_is_null() -> bool {
    host::nsapp_is_null()
}

#[cfg(test)]
pub(super) fn has_host_content_view(mtm: MainThreadMarker) -> bool {
    host::find_host_content_view(mtm).is_some()
}
