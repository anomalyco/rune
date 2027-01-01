//! Event dispatch and prepare/present helpers for shared-state [`PopupHost`] popups.

use crate::runtime::Unhandled;
use crate::time::Instant;
use crate::{Key, Mods, TouchPhase};

use super::super::super::machine::{PopupEffect, PopupEvent};
use super::super::super::placement::sanitize_scale_factor;
use super::super::super::types::{
    PopupAnchorRect, PopupDismissReason, PopupId, PopupInputKind, PopupNotification,
};
use super::super::backend::{BackendEvent, BackendKeyEvent, PresentOutcome};
use super::super::content::PopupContent;
use super::super::input::{HostPointerEffect, HostPointerEvent, step_host_pointer};
use super::super::runtime::PopupKeyDispatch;
use super::super::{PopupHost, ScaleAuthority, expand_surface_rect};
use super::with_taken_content;

pub(super) fn mapped_surface_geom(host: &PopupHost, id: PopupId) -> Option<(PopupAnchorRect, f32)> {
    let entry = host.entries.get(&id)?;
    if !entry.state.is_mapped() {
        return None;
    }
    let rect = expand_surface_rect(entry.state.rect()?, host.effective_shadow_insets(id));
    Some((rect, entry.effective_scale(host.scale_factor)))
}

fn dismiss_outside_click_descendants(host: &mut PopupHost, ancestor: PopupId) {
    for child in host.direct_live_children_reverse(ancestor) {
        let wants = host
            .entries
            .get(&child)
            .is_some_and(|e| e.state.is_open() && e.dismiss_on_outside_click);
        if wants {
            host.dismiss(child, PopupDismissReason::OutsideClick);
        } else {
            dismiss_outside_click_descendants(host, child);
        }
    }
}

pub(super) fn finish_shared_input<S: 'static>(
    state: &mut S,
    get_host: &dyn Fn(&mut S) -> &mut PopupHost,
    id: PopupId,
    rect: PopupAnchorRect,
    scale: f32,
    now: Instant,
    prior_mutated: bool,
) -> bool {
    let (dark, srgb) = {
        let h = get_host(state);
        (h.system_dark, h.srgb_blend)
    };
    let Some((flush_mut, shell_close, user_close, dirty)) =
        with_taken_content(state, get_host, id, |s, content| {
            let m = content.flush_input_shared(s, rect, scale, dark, srgb, now);
            (
                m,
                content.take_shell_close(),
                content.take_user_close_request(),
                content.is_dirty(),
            )
        })
    else {
        return prior_mutated;
    };
    let mutated = prior_mutated || flush_mut;
    let h = get_host(state);
    if dirty {
        if let Some(entry) = h.entries.get_mut(&id) {
            entry.frame_wait.on_new_work();
        }
        h.reset_frame_retry();
    }
    if mutated
        && let Some(shared) = h.shared.as_deref_mut()
    {
        let rev = shared.bump_revision();
        if let Some(content) = h.entries.get_mut(&id).and_then(|e| e.content.as_deref_mut()) {
            content.set_shared_seen_revision(rev);
        }
    }
    if shell_close {
        h.dismiss(id, PopupDismissReason::Programmatic);
        return mutated;
    } else if user_close {
        h.dismiss(id, PopupDismissReason::Escape);
        return mutated;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let mutated = mutated | super::focus::observe_popup_focus(state, get_host, id, now);
    mutated
}

fn apply_shared_pointer_effects<S: 'static>(
    state: &mut S,
    get_host: &dyn Fn(&mut S) -> &mut PopupHost,
    effects: crate::machine::Effects<HostPointerEffect>,
    now: Instant,
) -> bool {
    let mut mutated = false;
    for effect in effects {
        let target = match effect {
            HostPointerEffect::Leave(id)
            | HostPointerEffect::Cancel(id)
            | HostPointerEffect::Move { id, .. } => id,
        };
        let is_shared = get_host(state)
            .entries
            .get(&target)
            .and_then(|e| e.content.as_deref())
            .is_some_and(PopupContent::is_shared);
        if !is_shared {
            let h = get_host(state);
            match effect {
                HostPointerEffect::Leave(id) => h.route_pointer_leave(id, now),
                HostPointerEffect::Cancel(id) => h.route_pointer_cancel(id, now),
                HostPointerEffect::Move { id, x, y } => h.route_pointer_move(id, x, y, now),
            }
            continue;
        }
        let (mapped, dark, srgb) = {
            let h = get_host(state);
            (mapped_surface_geom(h, target), h.system_dark, h.srgb_blend)
        };
        match effect {
            HostPointerEffect::Leave(id) => {
                let Some((rect, scale)) = mapped else { continue };
                let m = with_taken_content(state, get_host, id, |s, content| {
                    let m = content.ensure_laid_out_shared(s, rect, scale, dark, srgb, now);
                    content.pointer_leave();
                    m
                })
                .unwrap_or(false);
                mutated |= finish_shared_input(state, get_host, id, rect, scale, now, m);
            }
            HostPointerEffect::Cancel(id) => {
                let m = with_taken_content(state, get_host, id, |s, content| {
                    let m = mapped.is_some_and(|(r, sc)| {
                        content.ensure_laid_out_shared(s, r, sc, dark, srgb, now)
                    });
                    content.cancel_pointer();
                    m
                })
                .unwrap_or(false);
                if let Some((rect, scale)) = mapped {
                    mutated |= finish_shared_input(state, get_host, id, rect, scale, now, m);
                } else {
                    mutated |= m;
                }
            }
            HostPointerEffect::Move { id, x, y } => {
                let Some((rect, scale)) = mapped else { continue };
                let res = with_taken_content(state, get_host, id, |s, content| {
                    let m1 = content.ensure_laid_out_shared(s, rect, scale, dark, srgb, now);
                    let (moved, m2) = content.pointer_move_shared(s, x, y);
                    (moved, m1 || m2)
                });
                if let Some((true, m)) = res {
                    mutated |= finish_shared_input(state, get_host, id, rect, scale, now, m);
                } else if let Some((false, m)) = res {
                    mutated |= m;
                }
            }
        }
    }
    mutated
}

pub(super) fn prepare_and_present_shared<S: 'static>(
    state: &mut S,
    get_host: &dyn Fn(&mut S) -> &mut PopupHost,
    id: PopupId,
    serial: Option<u32>,
    rect: PopupAnchorRect,
    scale: f32,
    now: Instant,
) -> (bool, bool) {
    let (surface_rect, dark, srgb, rev) = {
        let h = get_host(state);
        if !h.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return (false, false);
        }
        let bleed = h.effective_shadow_insets(id);
        let rev = h.shared.as_deref().map_or(0, |s| s.revision);
        (expand_surface_rect(rect, bleed), h.system_dark, h.srgb_blend, rev)
    };
    let Some((mutated, shell_close, user_close)) =
        with_taken_content(state, get_host, id, |s, content| {
            content.set_shared_seen_revision(rev);
            let m = content.prepare_shared(s, surface_rect, scale, dark, srgb, now);
            (m, content.take_shell_close(), content.take_user_close_request())
        })
    else {
        return (false, false);
    };
    let h = get_host(state);
    if mutated
        && let Some(shared) = h.shared.as_deref_mut()
    {
        let new_rev = shared.bump_revision();
        if let Some(content) = h.entries.get_mut(&id).and_then(|e| e.content.as_deref_mut()) {
            content.set_shared_seen_revision(new_rev);
        }
    }
    if !h.entries.get(&id).is_some_and(|e| e.state.is_open()) {
        return (mutated, false);
    }
    let mut deferred = false;
    match h.present_prepared_surface(id, serial, rect, scale) {
        Ok(PresentOutcome::Presented) => {
            if let Some(configure_serial) = serial {
                h.step_popup_at(id, PopupEvent::FrameCommitted { configure_serial }, now);
            }
            if shell_close {
                h.dismiss(id, PopupDismissReason::Programmatic);
            } else if user_close {
                h.dismiss(id, PopupDismissReason::Escape);
            }
        }
        Ok(PresentOutcome::Deferred | PresentOutcome::DeferredForFrameCallback) => {
            deferred = true;
        }
        Err(reason) => h.fail_popup_surface(id, reason),
    }
    #[cfg(not(target_arch = "wasm32"))]
    let mutated = mutated | super::focus::observe_popup_focus(state, get_host, id, now);
    (mutated, deferred)
}

pub(super) fn dispatch_shared_event<S: 'static>(
    state: &mut S,
    get_host: &dyn Fn(&mut S) -> &mut PopupHost,
    ev: BackendEvent,
    deferred: &mut Vec<PopupId>,
    now: Instant,
) -> bool {
    match ev {
        BackendEvent::Configured { id, serial, rect } => {
            let pending = {
                let h = get_host(state);
                let effective_scale = h.entries.get(&id).and_then(|e| match e.scale_authority {
                    ScaleAuthority::ProtocolFractional(s) => Some(s),
                    ScaleAuthority::Parent => None,
                });
                if let Some(entry) = h.entries.get_mut(&id) {
                    entry.frame_wait.on_new_work();
                }
                h.reset_frame_retry();
                let effects = h.step_state_only(
                    id,
                    PopupEvent::Configured {
                        rect,
                        serial,
                        scale_factor: effective_scale,
                    },
                );
                let (mut ack, mut geom, mut pres) = (None, None, None);
                let mut rest = super::super::super::machine::PopupEffects::none();
                for eff in effects {
                    match eff {
                        PopupEffect::AckConfigure { serial } => ack = Some(serial),
                        PopupEffect::CommitWindowGeometry { width, height } => {
                            geom = Some((width, height));
                        }
                        PopupEffect::PresentFrame {
                            rect,
                            scale_factor,
                            configure_serial,
                        } => pres = Some((rect, scale_factor, configure_serial)),
                        other => rest.push(other),
                    }
                }
                h.apply_effects(id, rest, Some(deferred), now);
                pres.map(|(r, sc, ps)| {
                    let s = ack.unwrap_or(ps);
                    let (w, ht) = geom.unwrap_or((r.width(), r.height()));
                    let cr = PopupAnchorRect::new(r.x(), r.y(), w, ht);
                    let auth = h.entries.get(&id).map_or(sc, |e| e.effective_scale(sc));
                    (s, cr, auth)
                })
            };
            if let Some((s, cr, auth)) = pending {
                let (m, was_def) =
                    prepare_and_present_shared(state, get_host, id, Some(s), cr, auth, now);
                if was_def && !deferred.contains(&id) {
                    deferred.push(id);
                }
                return m;
            }
            false
        }
        BackendEvent::PreferredScale { id, scale_factor } => {
            let h = get_host(state);
            if h.entries
                .get(&id)
                .is_some_and(|e| matches!(e.scale_authority, ScaleAuthority::ProtocolFractional(_)))
            {
                return false;
            }
            h.step_popup_tracking(id, PopupEvent::ScaleChanged { scale_factor }, deferred, now);
            false
        }
        BackendEvent::PreferredFractionalScale { id, scale_factor } => {
            let sanitized = sanitize_scale_factor(scale_factor);
            let h = get_host(state);
            if let Some(entry) = h.entries.get_mut(&id) {
                entry.scale_authority = ScaleAuthority::ProtocolFractional(sanitized);
            }
            h.step_popup_tracking(
                id,
                PopupEvent::ScaleChanged {
                    scale_factor: sanitized,
                },
                deferred,
                now,
            );
            false
        }
        BackendEvent::PointerEnter { id, x, y } | BackendEvent::PointerMotion { id, x, y } => {
            let effects = {
                let h = get_host(state);
                if !h.entries.get(&id).is_some_and(|e| e.state.is_open()) {
                    return false;
                }
                step_host_pointer(&mut h.pointer_focus, HostPointerEvent::Move { id, x, y })
            };
            apply_shared_pointer_effects(state, get_host, effects, now)
        }
        BackendEvent::PointerLeave { id } => {
            let effects = step_host_pointer(
                &mut get_host(state).pointer_focus,
                HostPointerEvent::Leave { id },
            );
            apply_shared_pointer_effects(state, get_host, effects, now)
        }
        BackendEvent::PointerCancel { id } => {
            let effects = step_host_pointer(
                &mut get_host(state).pointer_focus,
                HostPointerEvent::Cancel { id },
            );
            apply_shared_pointer_effects(state, get_host, effects, now)
        }
        BackendEvent::PointerButton {
            id,
            seat,
            serial,
            button,
            pressed,
            x,
            y,
        } => {
            let leave_effects = {
                let h = get_host(state);
                if pressed {
                    let _ = h.serials.record(seat, serial, PopupInputKind::Pointer);
                }
                h.push_notification(PopupNotification::PointerButtonOnPopup {
                    id,
                    seat,
                    serial,
                    pressed,
                    x,
                    y,
                });
                if !h.entries.get(&id).is_some_and(|e| e.state.is_open()) {
                    return false;
                }
                if pressed {
                    dismiss_outside_click_descendants(h, id);
                }
                let mut leaves = crate::machine::Effects::none();
                for eff in step_host_pointer(&mut h.pointer_focus, HostPointerEvent::Move { id, x, y }) {
                    if matches!(eff, HostPointerEffect::Leave(_)) {
                        leaves.push(eff);
                    }
                }
                leaves
            };
            let mut mutated = apply_shared_pointer_effects(state, get_host, leave_effects, now);
            let (mapped, dark, srgb) = {
                let h = get_host(state);
                (mapped_surface_geom(h, id), h.system_dark, h.srgb_blend)
            };
            let Some((rect, scale)) = mapped else {
                return mutated;
            };
            let res = with_taken_content(state, get_host, id, |s, content| {
                let m1 = content.ensure_laid_out_shared(s, rect, scale, dark, srgb, now);
                let (delivered, m2) = content.pointer_button_shared(s, x, y, button, pressed);
                (delivered, m1 || m2)
            });
            if let Some((true, m)) = res {
                mutated |= finish_shared_input(state, get_host, id, rect, scale, now, m);
            } else if let Some((false, m)) = res {
                mutated |= m;
            }
            mutated
        }
        BackendEvent::PointerWheel { id, x, y, wheel } => {
            let (mapped, dark, srgb) = {
                let h = get_host(state);
                (mapped_surface_geom(h, id), h.system_dark, h.srgb_blend)
            };
            let Some((rect, scale)) = mapped else {
                return false;
            };
            let res = with_taken_content(state, get_host, id, |s, content| {
                let m1 = content.ensure_laid_out_shared(s, rect, scale, dark, srgb, now);
                let (delivered, m2) = content.pointer_wheel_shared(s, x, y, wheel);
                (delivered, m1 || m2)
            });
            match res {
                Some((true, m)) => finish_shared_input(state, get_host, id, rect, scale, now, m),
                Some((false, m)) => m,
                None => false,
            }
        }
        BackendEvent::Touch {
            id,
            touch_id,
            seat,
            serial,
            phase,
            x,
            y,
        } => {
            let (mapped, dark, srgb) = {
                let h = get_host(state);
                if phase == TouchPhase::Started {
                    let _ = h.serials.record(seat, serial, PopupInputKind::Touch);
                }
                if !h.entries.get(&id).is_some_and(|e| e.state.is_open()) {
                    return false;
                }
                if phase == TouchPhase::Started {
                    dismiss_outside_click_descendants(h, id);
                }
                (mapped_surface_geom(h, id), h.system_dark, h.srgb_blend)
            };
            let Some((rect, scale)) = mapped else {
                return false;
            };
            let res = with_taken_content(state, get_host, id, |s, content| {
                let m1 = content.ensure_laid_out_shared(s, rect, scale, dark, srgb, now);
                let (delivered, m2) = content.touch_shared(s, touch_id, phase, x, y);
                (delivered, m1 || m2)
            });
            match res {
                Some((true, m)) => finish_shared_input(state, get_host, id, rect, scale, now, m),
                Some((false, m)) => m,
                None => false,
            }
        }
        BackendEvent::KeyboardFocus { id, focused } => {
            let mapped = {
                let h = get_host(state);
                if !h.entries.contains_key(&id) {
                    return false;
                }
                h.step_popup_at(id, PopupEvent::KeyboardFocusChanged { focused }, now);
                h.push_notification(PopupNotification::KeyboardFocusChanged { id, focused });
                mapped_surface_geom(h, id)
            };
            let m = with_taken_content(state, get_host, id, |s, content| {
                content.sync_idle_clock(now);
                content.window_focus_shared(s, focused)
            })
            .unwrap_or(false);
            if let Some((rect, scale)) = mapped {
                finish_shared_input(state, get_host, id, rect, scale, now, m)
            } else {
                m
            }
        }
        BackendEvent::KeyboardModifiers {
            id,
            mods,
            modifier_state,
        } => {
            let (mapped, dark, srgb) = {
                let h = get_host(state);
                #[cfg(not(target_arch = "wasm32"))]
                if h.entries.get(&id).is_some_and(|e| e.state.is_open())
                    && let Some(shared) = h.shared.as_deref_mut()
                    && shared.focus.mods_to_parent.last() != Some(&(mods, modifier_state))
                {
                    if shared.focus.mods_to_parent.len() >= 16 {
                        shared.focus.mods_to_parent.pop();
                    }
                    shared.focus.mods_to_parent.push((mods, modifier_state));
                }
                (mapped_surface_geom(h, id), h.system_dark, h.srgb_blend)
            };
            let Some((rect, scale)) = mapped else {
                return false;
            };
            let res = with_taken_content(state, get_host, id, |s, content| {
                let m1 = content.ensure_laid_out_shared(s, rect, scale, dark, srgb, now);
                let (queued, m2) = content.set_modifiers_shared(s, mods, modifier_state);
                (queued, m1 || m2)
            });
            match res {
                Some((true, m)) => finish_shared_input(state, get_host, id, rect, scale, now, m),
                Some((false, m)) => m,
                None => false,
            }
        }
        BackendEvent::KeyboardKey(key) => {
            let BackendKeyEvent {
                id,
                seat,
                serial,
                physical,
                logical,
                text,
                consumed_mods,
                logical_modifier,
                mods,
                modifier_state,
                pressed,
                repeat,
            } = *key;
            let is_plain_escape = pressed
                && !repeat
                && logical
                    .as_ref()
                    .is_some_and(|ev| ev.key == Key::Escape && ev.mods == Mods::default());
            #[cfg(not(target_arch = "wasm32"))]
            let id = {
                let h = get_host(state);
                let esc = h.entries.get(&id).is_some_and(|e| e.state.is_open() && e.dismiss_on_escape);
                if super::focus::should_forward_popup_key_to_parent(h, id, is_plain_escape && esc) {
                    if pressed && !repeat {
                        let _ = h.serials.record(seat, serial, PopupInputKind::Keyboard);
                    }
                    let phys = physical.map(|code| crate::PhysicalInput::Key {
                        key: code,
                        mods,
                        pressed,
                        repeat,
                        text,
                        consumed_mods,
                    });
                    if let Some(shared) = h.shared.as_deref_mut() {
                        shared.focus.keys_to_parent.push(
                            crate::runtime::api::shared_popup::ForwardedParentKey {
                                physical: phys,
                                logical,
                                logical_modifier,
                                modifier_state,
                                pressed,
                                repeat,
                            },
                        );
                    }
                    return false;
                }
                super::focus::redirect_popup_key_target(h, id)
            };
            let (dismiss_on_escape, mapped, dark, srgb) = {
                let h = get_host(state);
                if pressed && !repeat {
                    let _ = h.serials.record(seat, serial, PopupInputKind::Keyboard);
                }
                let Some((is_open, esc, has_content)) = h
                    .entries
                    .get(&id)
                    .map(|e| (e.state.is_open(), e.dismiss_on_escape, e.content.is_some()))
                else {
                    return false;
                };
                if !is_open {
                    return false;
                }
                let mapped = mapped_surface_geom(h, id);
                if !has_content || mapped.is_none() {
                    if is_plain_escape && esc {
                        h.dismiss(id, PopupDismissReason::Escape);
                    }
                    return false;
                }
                (esc, mapped, h.system_dark, h.srgb_blend)
            };
            let Some((rect, scale)) = mapped else {
                return false;
            };
            let unhandled = (is_plain_escape && dismiss_on_escape).then_some(Unhandled::Close);
            let res = with_taken_content(state, get_host, id, |s, content| {
                let m1 = content.ensure_laid_out_shared(s, rect, scale, dark, srgb, now);
                let (queued, m2) = content.keyboard_key_shared(
                    s,
                    PopupKeyDispatch {
                        physical,
                        logical,
                        text,
                        consumed_mods,
                        logical_modifier,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                        unhandled,
                    },
                );
                (queued, m1 || m2)
            });
            match res {
                Some((true, m)) => finish_shared_input(state, get_host, id, rect, scale, now, m),
                Some((false, m)) => {
                    if is_plain_escape && dismiss_on_escape {
                        get_host(state).dismiss(id, PopupDismissReason::Escape);
                    }
                    m
                }
                None => false,
            }
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        BackendEvent::FileDrop { id, step } => {
            let (mapped, dark, srgb) = {
                let h = get_host(state);
                if !h
                    .entries
                    .get(&id)
                    .is_some_and(|e| e.state.is_open() && !e.passive)
                {
                    return false;
                }
                (mapped_surface_geom(h, id), h.system_dark, h.srgb_blend)
            };
            let Some((rect, scale)) = mapped else {
                return false;
            };
            let res = with_taken_content(state, get_host, id, |s, content| {
                let m1 = content.ensure_laid_out_shared(s, rect, scale, dark, srgb, now);
                let queued = content.file_drop(*step);
                (queued, m1)
            });
            match res {
                Some((true, m)) => finish_shared_input(state, get_host, id, rect, scale, now, m),
                Some((false, m)) => m,
                None => false,
            }
        }
        _ => false,
    }
}
