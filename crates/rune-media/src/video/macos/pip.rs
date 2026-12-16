//! Native macOS Picture-in-Picture (`AVPictureInPictureController` via `AVKit`) backed by the
//! clip's existing `AVPlayer`.
//!
//! `AVKit` is linked as a system framework and messaged through `rune-objc` runtime class lookup so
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
use super::MainThreadMarker;
use super::pip_state::{PipEffect, PipEvent, layer_bounds};
use crate::video::Shared;
use rune_core::machine::Effects;
use rune_core::main_queue::on_main;
use rune_objc::av_foundation::{AVPlayer, AVPlayerItemVideoOutput, AVPlayerLayer};
use rune_objc::foundation::{NSKeyValueObservingOptions, NSString};
use rune_objc::{
    AnyObject, BOOL, Block, CGPoint, CGRect, CGSize, Class, Id, Imp, Retained, Sel, YES, class,
    from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, register_once, sel,
};
use std::ffi::{CStr, c_void};
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

#[link(name = "AVKit", kind = "framework")]
unsafe extern "C" {}

const IVAR_NAME: &CStr = c"_rune_ivars";
static PIP_DELEGATE_CLS: OnceLock<&'static Class> = OnceLock::new();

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

struct PipDelegateIvars {
    clip: Weak<Shared>,
    slot: Arc<PipSlot>,
    alive: Arc<AtomicBool>,
}

/// # Safety
/// `this` must be null or a live `RuneMacPipDelegate` instance.
unsafe fn run_caught(this: *mut AnyObject, f: impl FnOnce(&Arc<Shared>, &Arc<PipSlot>)) {
    // SAFETY: forwarded from caller.
    let Some(slot) = (unsafe { ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME) }) else {
        return;
    };
    // SAFETY: `slot` is an aligned initialized ivar pointer.
    let raw = unsafe { *slot };
    if raw.is_null() {
        return;
    }
    // SAFETY: `raw` is the live `Box<PipDelegateIvars>` owned by `this` until `dealloc`.
    let ivars = unsafe { &*raw.cast::<PipDelegateIvars>() };
    if !ivars.alive.load(Ordering::Acquire) {
        return;
    }
    let Some(clip) = ivars.clip.upgrade() else { return };
    let slot = Arc::clone(&ivars.slot);
    let _ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || f(&clip, &slot))).is_ok();
}

unsafe extern "C-unwind" fn pip_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is a live `RuneMacPipDelegate` being deallocated; `_rune_ivars` holds null
    // or a uniquely owned `Box<PipDelegateIvars>` written by `new_pip_delegate`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME) {
            let raw = slot.replace(ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<PipDelegateIvars>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

unsafe extern "C-unwind" fn pip_did_start(this: *mut AnyObject, _cmd: Sel, _controller: *mut AnyObject) {
    // SAFETY: `this` is the live `RuneMacPipDelegate` invoked by AVKit.
    unsafe {
        run_caught(this, |clip, slot| {
            let effects = slot.step(PipEvent::DidStart);
            run_effects(clip, None, effects, true);
        });
    }
}

unsafe extern "C-unwind" fn pip_will_stop(this: *mut AnyObject, _cmd: Sel, _controller: *mut AnyObject) {
    // SAFETY: `this` is the live `RuneMacPipDelegate` invoked by AVKit.
    unsafe {
        run_caught(this, |clip, slot| {
            let effects = slot.step(PipEvent::WillStop);
            run_effects(clip, None, effects, true);
        });
    }
}

unsafe extern "C-unwind" fn pip_did_stop(this: *mut AnyObject, _cmd: Sel, controller: *mut AnyObject) {
    // SAFETY: `this` is the live `RuneMacPipDelegate` invoked by AVKit on the main thread, and
    // `controller` is null or the live `AVPictureInPictureController`.
    unsafe {
        run_caught(this, |clip, slot| {
            let possible = read_possible_ptr(controller);
            let effects = slot.step(PipEvent::DidStop { possible });
            run_effects(clip, None, effects, true);
        });
    }
}

unsafe extern "C-unwind" fn pip_failed_to_start(
    this: *mut AnyObject,
    _cmd: Sel,
    controller: *mut AnyObject,
    _error: *mut AnyObject,
) {
    // SAFETY: `this` is the live `RuneMacPipDelegate` invoked by AVKit on the main thread, and
    // `controller` is null or the live `AVPictureInPictureController`.
    unsafe {
        run_caught(this, |clip, slot| {
            let possible = read_possible_ptr(controller);
            let effects = slot.step(PipEvent::FailedToStart { possible });
            run_effects(clip, None, effects, true);
        });
    }
}

unsafe extern "C-unwind" fn pip_restore_ui(
    this: *mut AnyObject,
    _cmd: Sel,
    _controller: *mut AnyObject,
    completion_handler: *mut Block<dyn Fn(BOOL)>,
) {
    // SAFETY: `this` is the live `RuneMacPipDelegate` invoked by AVKit.
    unsafe {
        run_caught(this, |clip, slot| {
            let effects = slot.step(PipEvent::RestoreUi);
            run_effects(clip, None, effects, true);
        });
    }
    if !completion_handler.is_null() {
        // SAFETY: AVKit passes a valid Objective-C completion block (`void (^)(BOOL)`).
        // Invoking it unconditionally after `run_caught` ensures macOS never hangs.
        unsafe { (*completion_handler).call((YES,)) };
    }
}

unsafe extern "C-unwind" fn pip_observe_value(
    this: *mut AnyObject,
    _cmd: Sel,
    _key_path: *mut AnyObject,
    object: *mut AnyObject,
    _change: *mut AnyObject,
    context: *mut c_void,
) {
    if context == kvo_context() {
        // SAFETY: `this` is the live `RuneMacPipDelegate` registered for `kvo_context()` on the
        // main thread, and `object` is null or our observed `AVPictureInPictureController`.
        unsafe {
            run_caught(this, |clip, slot| {
                let possible = read_possible_ptr(object);
                let effects = slot.step(PipEvent::PossibleChanged(possible));
                run_effects(clip, None, effects, true);
            });
        }
    } else if context == player_kvo_context() {
        // SAFETY: `this` is the live `RuneMacPipDelegate` registered for `player_kvo_context()`.
        unsafe {
            run_caught(this, |clip, slot| {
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

fn pip_delegate_class() -> &'static Class {
    register_once(
        &PIP_DELEGATE_CLS,
        class!(NSObject),
        c"RuneMacPipDelegate",
        |builder| {
            // SAFETY: `*mut c_void` matches Objective-C type encoding `^v`.
            let added_ivar = unsafe { builder.add_ivar::<*mut c_void>(IVAR_NAME, c"^v") };
            assert!(added_ivar, "failed to add _rune_ivars to RuneMacPipDelegate");
            // SAFETY: each `IMP` transmute matches the exact Objective-C selector and encoding.
            unsafe {
                let dealloc = mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(pip_dealloc);
                assert!(builder.add_method(sel!(dealloc), dealloc, c"v@:"));

                type OneArg = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
                assert!(builder.add_method(
                    sel!(pictureInPictureControllerDidStartPictureInPicture:),
                    mem::transmute::<OneArg, Imp>(pip_did_start),
                    c"v@:@",
                ));
                assert!(builder.add_method(
                    sel!(pictureInPictureControllerWillStopPictureInPicture:),
                    mem::transmute::<OneArg, Imp>(pip_will_stop),
                    c"v@:@",
                ));
                assert!(builder.add_method(
                    sel!(pictureInPictureControllerDidStopPictureInPicture:),
                    mem::transmute::<OneArg, Imp>(pip_did_stop),
                    c"v@:@",
                ));

                type TwoArg = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);
                assert!(builder.add_method(
                    sel!(pictureInPictureController:failedToStartPictureInPictureWithError:),
                    mem::transmute::<TwoArg, Imp>(pip_failed_to_start),
                    c"v@:@@",
                ));

                type RestoreArg = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut Block<dyn Fn(BOOL)>);
                assert!(builder.add_method(
                    sel!(pictureInPictureController:restoreUserInterfaceForPictureInPictureStopWithCompletionHandler:),
                    mem::transmute::<RestoreArg, Imp>(pip_restore_ui),
                    c"v@:@@?",
                ));

                type KvoArg = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, *mut c_void);
                assert!(builder.add_method(
                    sel!(observeValueForKeyPath:ofObject:change:context:),
                    mem::transmute::<KvoArg, Imp>(pip_observe_value),
                    c"v@:@@@^v",
                ));
            }
        },
    )
}

fn new_pip_delegate(ivars: PipDelegateIvars, _mtm: MainThreadMarker) -> Retained<AnyObject> {
    let cls = pip_delegate_class();
    // SAFETY: `cls` is a registered `NSObject` subclass responding to `+alloc`/`-init`.
    let raw: Id = unsafe {
        let alloc: Id = msg_send![cls, alloc];
        msg_send![alloc, init]
    };
    // SAFETY: `raw` is a `+1` retained instance returned by `alloc`/`init`.
    let obj = unsafe { Retained::from_retained(raw) }
        .expect("RuneMacPipDelegate alloc/init returned nil");
    let boxed = Box::into_raw(Box::new(ivars)).cast::<c_void>();
    // SAFETY: `_rune_ivars` was registered as `*mut c_void` on `RuneMacPipDelegate`, and no
    // other reference to `obj` exists before we store `boxed` and return it.
    unsafe {
        let slot = ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), IVAR_NAME)
            .expect("RuneMacPipDelegate missing _rune_ivars");
        slot.write(boxed);
    }
    obj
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
    delegate: Retained<AnyObject>,
    alive: Arc<AtomicBool>,
    slot: Arc<PipSlot>,
    key_path: NSString,
    time_control_key_path: NSString,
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
        lookup_class(c"AVPlayerLayer")?;
        // SAFETY: `mtm` proves we are on the main thread, and `AVPlayerLayer` is an Objective-C
        // object subtype of `AnyObject`.
        let layer: Retained<AnyObject> = unsafe { AVPlayerLayer::with_player(Some(player)).cast() };
        set_layer_bounds(&layer, size);
        let host_view = host::attach_host_view(&layer, mtm);

        if let Some(output) = output {
            // Allow `AVPlayerLayer` / `AVPictureInPictureController` to receive rendered frames
            // while `AVPlayerItemVideoOutput` continues delivering inline pixel buffers.
            output.set_suppresses_player_rendering(false);
        }
        let Some(controller) = create_controller(ctrl_cls, &layer) else {
            if let Some(output) = output {
                output.set_suppresses_player_rendering(true);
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
        let delegate = new_pip_delegate(ivars, mtm);
        let key_path = NSString::from_str("pictureInPicturePossible");
        let time_control_key_path = NSString::from_str("timeControlStatus");
        // SAFETY: `controller`, `player`, and `delegate` are live main-thread objects;
        // `teardown_inner` removes both exact KVO observations and clears `delegate` before drop.
        let possible = unsafe {
            let _: () = msg_send![&controller, setDelegate: delegate.as_ptr()];
            let _: () = msg_send![
                &controller,
                addObserver: delegate.as_ptr(),
                forKeyPath: key_path.as_objc_ptr(),
                options: 0usize,
                context: kvo_context()
            ];
            player.add_observer_for_key_path(
                &delegate,
                &time_control_key_path,
                NSKeyValueObservingOptions::empty(),
                player_kvo_context(),
            );
            let possible: BOOL = msg_send![&controller, isPictureInPicturePossible];
            from_objc_bool(possible)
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
        let possible: BOOL = unsafe { msg_send![&self.controller, isPictureInPicturePossible] };
        from_objc_bool(possible)
    }

    fn read_active(&self) -> bool {
        // SAFETY: `controller` is a live `AVPictureInPictureController` on the main thread.
        let active: BOOL = unsafe { msg_send![&self.controller, isPictureInPictureActive] };
        from_objc_bool(active)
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
                &self.controller,
                removeObserver: self.delegate.as_ptr(),
                forKeyPath: self.key_path.as_objc_ptr(),
                context: kvo_context()
            ];
            self.player.remove_observer_for_key_path_context(
                &self.delegate,
                &self.time_control_key_path,
                player_kvo_context(),
            );
            let _: () = msg_send![&self.controller, setDelegate: ptr::null::<AnyObject>()];
            let active: BOOL = msg_send![&self.controller, isPictureInPictureActive];
            if from_objc_bool(active) {
                let _: () = msg_send![&self.controller, stopPictureInPicture];
            }
            let _: () = msg_send![&self.layer, setPlayer: ptr::null::<AnyObject>()];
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

fn supported_controller_class() -> Option<&'static Class> {
    let cls = lookup_class(c"AVPictureInPictureController")?;
    // SAFETY: `cls` is the `AVPictureInPictureController` class object from `AVKit`.
    let responds: BOOL =
        unsafe { msg_send![cls, respondsToSelector: sel!(isPictureInPictureSupported)] };
    if !from_objc_bool(responds) {
        return None;
    }
    // SAFETY: selector support was checked immediately above.
    let supported: BOOL = unsafe { msg_send![cls, isPictureInPictureSupported] };
    from_objc_bool(supported).then_some(cls)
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

fn create_controller(ctrl_cls: &Class, layer: &AnyObject) -> Option<Retained<AnyObject>> {
    if let Some(src_cls) = lookup_class(c"AVPictureInPictureControllerContentSource") {
        // SAFETY: `src_cls` and `ctrl_cls` are AVKit classes; `instancesRespondToSelector:` is standard.
        let (src_ok, ctrl_ok): (BOOL, BOOL) = unsafe {
            (
                msg_send![src_cls, instancesRespondToSelector: sel!(initWithPlayerLayer:)],
                msg_send![ctrl_cls, instancesRespondToSelector: sel!(initWithContentSource:)],
            )
        };
        if from_objc_bool(src_ok) && from_objc_bool(ctrl_ok) {
            // SAFETY: `layer` is a live `AVPlayerLayer`; both initializers were verified above
            // and return nullable +1 retained instances.
            unsafe {
                let src_alloc: Id = msg_send![src_cls, alloc];
                let src_raw: Id = msg_send![src_alloc, initWithPlayerLayer: ptr::from_ref(layer)];
                if let Some(source) = Retained::from_retained(src_raw) {
                    let ctrl_alloc: Id = msg_send![ctrl_cls, alloc];
                    let ctrl_raw: Id = msg_send![ctrl_alloc, initWithContentSource: source.as_ptr()];
                    if let Some(ctrl) = Retained::from_retained(ctrl_raw) {
                        return Some(ctrl);
                    }
                }
            }
        }
    }
    // SAFETY: `ctrl_cls` is `AVPictureInPictureController`.
    let legacy_ok: BOOL =
        unsafe { msg_send![ctrl_cls, instancesRespondToSelector: sel!(initWithPlayerLayer:)] };
    if !from_objc_bool(legacy_ok) {
        return None;
    }
    // SAFETY: `layer` is a live `AVPlayerLayer`; `initWithPlayerLayer:` returns a nullable +1 ref.
    unsafe {
        let alloc: Id = msg_send![ctrl_cls, alloc];
        let raw: Id = msg_send![alloc, initWithPlayerLayer: ptr::from_ref(layer)];
        Retained::from_retained(raw)
    }
}

/// # Safety
/// `ptr` must be null or a live `AVPictureInPictureController` accessed on the main thread.
unsafe fn read_possible_ptr(ptr: *mut AnyObject) -> bool {
    if ptr.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `ptr` is a live `AVPictureInPictureController` on the main thread.
    let possible: BOOL = unsafe { msg_send![ptr, isPictureInPicturePossible] };
    from_objc_bool(possible)
}

#[cfg(test)]
pub(super) fn delegate_class() -> &'static Class {
    pip_delegate_class()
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
