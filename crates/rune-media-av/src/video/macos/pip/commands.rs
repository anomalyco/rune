//! Attach the native controller and dispatch Picture-in-Picture state-machine effects.

use super::{ControllerHandle, PipController, PipSlot, is_supported, sync};
use crate::lock::lock;
use crate::video::macos::pip_state::{PipEffect, PipEvent, PipPhase, can_enter_pip_gate};
use crate::video::macos::{MainThreadMarker, Objects, park};
use crate::video::{Kind, Shared, playback_enabled};
use rune_objc::msg_send;
use rune_core::machine::Effects;
use rune_core::main_queue::on_main;
use std::sync::Arc;

/// Attaches a `PipController` to freshly built `Objects` if PiP was previously queried.
pub(in crate::video::macos) fn attach_to_objects(
    shared: &Arc<Shared>,
    slot: &Arc<PipSlot>,
    objects: &mut Objects,
    size: Option<(u32, u32)>,
    mtm: MainThreadMarker,
) -> Effects<PipEffect> {
    if objects.pip.is_some() {
        return Effects::none();
    }
    match PipController::attach(shared, slot, &objects.player, objects.output.as_deref(), size, mtm)
    {
        Some((pip, effects)) => {
            if let Some(looper) = objects.looper.as_ref() {
                for (_, out) in &looper.outputs {
                    out.set_suppresses_player_rendering(false);
                }
            }
            objects.pip = Some(pip);
            effects
        }
        None => Effects::none(),
    }
}

fn sync_or_attach(
    shared: &Arc<Shared>,
    slot: &Arc<PipSlot>,
    objects: &mut Objects,
    size: Option<(u32, u32)>,
    mtm: MainThreadMarker,
) -> Effects<PipEffect> {
    if let Some(pip) = objects.pip.as_mut() {
        pip.ensure_host_window(mtm);
        pip.update_bounds(size);
        let possible = pip.read_possible();
        slot.step(PipEvent::PossibleChanged(possible))
    } else {
        attach_to_objects(shared, slot, objects, size, mtm)
    }
}

/// Returns whether this clip can currently enter Picture-in-Picture on macOS.
pub(in crate::video) fn can_enter_picture_in_picture(shared: &Arc<Shared>) -> bool {
    if shared.kind != Kind::Video || !playback_enabled() || !is_supported() {
        return false;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        let (slot, needs_attach, failed) = {
            let native = lock(&shared.native);
            let failed = lock(&shared.ctl).failed();
            let needs_attach = !failed
                && native
                    .player
                    .as_ref()
                    .and_then(|p| p.objects.as_ref())
                    .is_some_and(|o| o.pip.is_none());
            (Arc::clone(&native.pip), needs_attach, failed)
        };
        slot.mark_interested();
        if needs_attach {
            let clip = Arc::downgrade(shared);
            on_main(move || {
                if let Some(clip) = clip.upgrade()
                    && can_enter_picture_in_picture(&clip)
                {
                    notify_view_change(&clip);
                }
            });
        }
        return can_enter_pip_gate(shared.kind, true, failed, true, slot.phase());
    };
    let (failed, phase, handle, pending) = {
        let mut native = lock(&shared.native);
        native.pip.mark_interested();
        let slot = Arc::clone(&native.pip);
        let (failed, size) = {
            let c = lock(&shared.ctl);
            (c.failed(), c.size)
        };
        let mut pending = Effects::none();
        let mut handle = None;
        if !failed
            && let Some(objects) = native.player.as_mut().and_then(|p| p.objects.as_mut())
        {
            for effect in sync_or_attach(shared, &slot, objects, size, mtm) {
                // Skip `WakeViews` here because the caller is already observing the live value.
                if effect != PipEffect::WakeViews {
                    pending.push(effect);
                }
            }
            handle = objects.pip.as_ref().map(PipController::handle);
        }
        (failed, slot.phase(), handle, pending)
    };
    if !pending.is_empty() {
        run_effects(shared, handle.as_ref(), pending, true);
    }
    can_enter_pip_gate(shared.kind, true, failed, true, phase)
}

/// Requests native Picture-in-Picture for a macOS video clip.
pub(in crate::video) fn request_picture_in_picture(shared: &Arc<Shared>) {
    if shared.kind != Kind::Video || !playback_enabled() || !is_supported() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        let clip = Arc::downgrade(shared);
        on_main(move || {
            if let Some(clip) = clip.upgrade() {
                request_picture_in_picture(&clip);
            }
        });
        return;
    };
    let (handle, effects) = {
        let mut native = lock(&shared.native);
        native.pip.mark_interested();
        let slot = Arc::clone(&native.pip);
        let (failed, size) = {
            let c = lock(&shared.ctl);
            (c.failed(), c.size)
        };
        if failed {
            return;
        }
        let Some(objects) = native.player.as_mut().and_then(|p| p.objects.as_mut()) else {
            return;
        };
        let mut effects = sync_or_attach(shared, &slot, objects, size, mtm);
        if objects.pip.is_none() {
            return;
        }
        effects.extend(slot.step(PipEvent::RequestStart));
        let Some(handle) = objects.pip.as_ref().map(PipController::handle) else {
            return;
        };
        (handle, effects)
    };
    run_effects(shared, Some(&handle), effects, false);
}

/// Exits native Picture-in-Picture for a macOS video clip if active or pending.
pub(in crate::video) fn exit_picture_in_picture(shared: &Arc<Shared>) {
    if shared.kind != Kind::Video || !playback_enabled() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        let clip = Arc::downgrade(shared);
        on_main(move || {
            if let Some(clip) = clip.upgrade() {
                exit_picture_in_picture(&clip);
            }
        });
        return;
    };
    let (handle, effects) = {
        let mut native = lock(&shared.native);
        if let Some(pip) =
            native.player.as_mut().and_then(|p| p.objects.as_mut()).and_then(|o| o.pip.as_mut())
        {
            pip.ensure_host_window(mtm);
        }
        let effects = native.pip.step(PipEvent::RequestStop);
        let handle = native
            .player
            .as_ref()
            .and_then(|p| p.objects.as_ref())
            .and_then(|o| o.pip.as_ref())
            .map(PipController::handle);
        (handle, effects)
    };
    run_effects(shared, handle.as_ref(), effects, false);
}

/// Whether AVKit currently reports this macOS video clip in Picture-in-Picture.
pub(in crate::video) fn is_picture_in_picture(shared: &Shared) -> bool {
    if shared.kind != Kind::Video {
        return false;
    }
    lock(&shared.native).pip.is_active()
}

/// Runs state-machine effects on the main thread outside `native` / `ctl` locks.
/// When `defer_avkit` is `true` (inside AVKit delegate/KVO callbacks or view queries), controller
/// commands and parking hop to `on_main` so AVKit is never re-entered mid-callback.
pub(super) fn run_effects(
    shared: &Arc<Shared>,
    handle: Option<&ControllerHandle>,
    effects: Effects<PipEffect>,
    defer_avkit: bool,
) {
    for effect in effects {
        match effect {
            PipEffect::StartController | PipEffect::StopController => {
                let start = effect == PipEffect::StartController;
                if defer_avkit {
                    let clip = Arc::downgrade(shared);
                    on_main(move || {
                        if let Some(clip) = clip.upgrade() {
                            invoke_controller_if(&clip, start);
                        }
                    });
                } else if let Some(h) = handle {
                    dispatch_controller(shared, h, start);
                }
            }
            PipEffect::RecycleController => {}
            PipEffect::SyncPlayback => sync::sync_pip_playback(shared, false),
            PipEffect::Unpark => park::unpark(shared),
            PipEffect::MaybePark if defer_avkit => {
                let clip = Arc::downgrade(shared);
                on_main(move || {
                    if let Some(clip) = clip.upgrade() {
                        maybe_park(&clip);
                    }
                });
            }
            PipEffect::MaybePark => maybe_park(shared),
            PipEffect::ResetStall => reset_stall(shared),
            PipEffect::WakeViews => notify_view_change(shared),
        }
    }
}

fn dispatch_controller(shared: &Arc<Shared>, handle: &ControllerHandle, start: bool) {
    if start {
        // SAFETY: main thread, no clip locks held; `controller` is retained.
        unsafe {
            let _: () = msg_send![&handle.controller, startPictureInPicture];
        }
    } else {
        sync::stop_controller(shared, handle);
    }
}

fn invoke_controller_if(shared: &Arc<Shared>, start: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let handle = {
        let mut native = lock(&shared.native);
        let phase = native.pip.phase();
        let valid = if start {
            matches!(phase, PipPhase::Starting { cancel: false })
        } else {
            matches!(phase, PipPhase::Stopping { acknowledged: false, .. })
        };
        if !valid {
            return;
        }
        let pip =
            native.player.as_mut().and_then(|p| p.objects.as_mut()).and_then(|o| o.pip.as_mut());
        pip.map(|p| {
            p.ensure_host_window(mtm);
            p.handle()
        })
    };
    if let Some(h) = handle {
        dispatch_controller(shared, &h, start);
    }
}

fn reset_stall(shared: &Arc<Shared>) {
    if let Ok(mut native) = shared.native.try_lock() {
        if let Some(player) = native.player.as_mut() {
            player.stalls.note_seek_started();
        }
        return;
    }
    let clip = Arc::downgrade(shared);
    on_main(move || {
        if let Some(clip) = clip.upgrade()
            && let Some(player) = lock(&clip.native).player.as_mut()
        {
            player.stalls.note_seek_started();
        }
    });
}

fn maybe_park(shared: &Arc<Shared>) {
    let now = rune_core::time::now();
    let should_park = {
        let native = lock(&shared.native);
        let seek_from_play = native.player.as_ref().is_some_and(|p| p.last_seek_from_play);
        let pip = native.pip.phase();
        let c = lock(&shared.ctl);
        park::evictable_with(&c, seek_from_play, pip, now)
    };
    if should_park {
        park::park(shared);
    }
}

fn notify_view_change(shared: &Arc<Shared>) {
    if let Ok(mut c) = shared.ctl.try_lock() {
        c.generation = c.generation.wrapping_add(1);
        drop(c);
        shared.settle(true);
        return;
    }
    let clip = Arc::downgrade(shared);
    on_main(move || {
        if let Some(clip) = clip.upgrade() {
            {
                let mut c = lock(&clip.ctl);
                c.generation = c.generation.wrapping_add(1);
            }
            clip.settle(true);
        }
    });
}
