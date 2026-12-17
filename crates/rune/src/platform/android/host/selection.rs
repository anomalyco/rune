//! Text-selection handle and toolbar JNI routing into the in-activity `selection` state machine.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::android_ffi::JNIEnv;

use crate::platform::android::machine::Event;
use crate::platform::android::selection::{self, HandleKind, Presentation};
use crate::platform::android::selection_jni;

use super::emit::dispatch;
use super::{HOST, Host, ViewBridge};

pub(super) fn step_selection(host: &mut Host, event: selection::Event) -> (Option<Presentation>, bool) {
    let mut latest: Option<Presentation> = None;
    let mut needs_frame = false;
    let mut pending_events = vec![event];
    let mut depth = 0u8;
    while let Some(ev) = pending_events.pop() {
        depth += 1;
        if depth > 4 {
            break;
        }
        for eff in selection::step(&mut host.selection, ev) {
            match eff {
                selection::Effect::GrabHandle { handle, x, y } => {
                    if host.stack.handle_grab(handle.to_runtime(), x, y) {
                        needs_frame = true;
                    }
                }
                selection::Effect::MoveHandle { x, y } => {
                    let _ = host.stack.handle_drag(x, y);
                    needs_frame = true;
                }
                selection::Effect::ReleaseHandle => {
                    host.stack.handle_release();
                    needs_frame = true;
                }
                selection::Effect::ResolveTextMenu(picked) => {
                    host.stack.resolve_text_menu(picked);
                    needs_frame = true;
                }
                selection::Effect::RequestTextMenu => {
                    if host.stack.open_selection_text_menu() {
                        let snap = host.stack.selection_snapshot();
                        let menu = host.stack.take_text_menu(snap.is_some_and(|s| s.can_select_all));
                        let now = host.now_secs();
                        pending_events.push(selection::Event::Sync { now, snapshot: snap, menu });
                        needs_frame = true;
                    }
                }
                selection::Effect::Apply(p) => {
                    latest = Some(p);
                }
            }
        }
    }
    (latest, needs_frame)
}

fn dispatch_selection_jni(env: *mut JNIEnv, make_event: impl FnOnce(&Host) -> Option<selection::Event>) {
    let mut pending_ui: Option<(Arc<Mutex<Option<ViewBridge>>>, f32, Presentation)> = None;
    let mut needs_frame = false;
    HOST.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(host) = borrow.as_mut() else { return };
        if host.state.is_inactive() { return; }
        let Some(ev) = make_event(host) else { return };
        let (apply, frame) = step_selection(host, ev);
        needs_frame = frame;
        if let Some(p) = apply {
            pending_ui = Some((Arc::clone(&host.bridge), host.current_scale(), p));
        }
    });
    if let Some((bridge, scale, p)) = pending_ui {
        // SAFETY: `env` is the UI thread's `JNIEnv*` and `HOST` is not borrowed.
        unsafe { selection_jni::apply_presentation_bridge(env, &bridge, scale, p) };
    }
    if needs_frame {
        let _ = dispatch(env, ptr::null_mut(), Event::Wake, ptr::null_mut());
    }
}

pub(crate) fn handle_selection_grab(env: *mut JNIEnv, handle: HandleKind, x_px: f32, y_px: f32) {
    dispatch_selection_jni(env, |host| {
        let s = host.current_scale();
        Some(selection::Event::HandleGrab { handle, x: x_px / s, y: y_px / s })
    });
}

pub(crate) fn handle_selection_move(env: *mut JNIEnv, x_px: f32, y_px: f32) {
    dispatch_selection_jni(env, |host| {
        let s = host.current_scale();
        Some(selection::Event::HandleMove { x: x_px / s, y: y_px / s })
    });
}

pub(crate) fn handle_selection_release(env: *mut JNIEnv) {
    dispatch_selection_jni(env, |host| Some(selection::Event::HandleRelease { now: host.now_secs() }));
}

pub(crate) fn handle_selection_caret_tap(env: *mut JNIEnv) {
    dispatch_selection_jni(env, |host| Some(selection::Event::CaretHandleTapped { now: host.now_secs() }));
}

pub(crate) fn handle_selection_toolbar_action(env: *mut JNIEnv, code: i32) {
    dispatch_selection_jni(env, |host| {
        Some(selection::Event::ToolbarAction { code, now: host.now_secs() })
    });
}
