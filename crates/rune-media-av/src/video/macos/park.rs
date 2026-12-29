//! Parked paused player pool: keeps at most `PARKED_PLAYERS` native players for fast resume
//! and evicts the oldest without dropping clip owners while holding the pool lock.

use super::pip_state::{PipPhase, evictable_guard};
use crate::lock::lock;
use crate::video::phases::{Event, SEEK_PATIENCE, Settle, Stage, step};
use crate::video::{Control, Kind, Shared};
use rune_core::time::Instant;
use std::sync::{Arc, Mutex, Weak};

/// Paused players that keep a native player (and its decoder) for a quick resume. Older paused
/// players are released; a video's last frame stays on screen and resuming recreates it.
const PARKED_PLAYERS: usize = 4;

/// Paused players holding a native player, oldest first.
static PARKED: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// Whether a clip holds a paused native player that can be parked or evicted without interrupting
/// active playback or a fresh user-initiated paused seek/step.
///
/// - Paused videos in `Stage::Loading` are always evictable — even when `c.pending` carries a
///   resume seek queued by `Event::PlayerMade` — because `Event::Parked` preserves both `c.time`
///   and `c.pending` for the next play or poster pull.
/// - Paused videos in `Stage::Ready` with an in-flight `Settle::Seeking` are evictable when the
///   seek started while playing (`seek_from_play`, e.g. a resume seek or loop restart interrupted
///   by scrolling off-screen) or once it ages past [`SEEK_PATIENCE`].
pub(in crate::video) fn evictable_with(
    c: &Control,
    seek_from_play: bool,
    pip: PipPhase,
    now: Instant,
) -> bool {
    if c.live_stream || !evictable_guard(!c.playing() && c.stage.has_player(), pip) {
        return false;
    }
    if c.kind != Kind::Video {
        return c.pending.is_none() && c.parkable();
    }
    match c.stage {
        Stage::Loading { .. } => true,
        Stage::Ready { settle, .. } => {
            if c.pending.is_some() {
                return false;
            }
            match settle {
                Settle::Still | Settle::Holding { .. } => true,
                Settle::Seeking { since, .. } => {
                    seek_from_play || now.saturating_duration_since(since) > SEEK_PATIENCE
                }
                Settle::Snapping { since, .. } => now.saturating_duration_since(since) > SEEK_PATIENCE,
            }
        }
        Stage::Unasked | Stage::Poster | Stage::Bare => false,
    }
}

pub(super) fn unpark(shared: &Arc<Shared>) {
    lock(&PARKED).retain(|w| w.strong_count() > 0 && !std::ptr::eq(w.as_ptr(), Arc::as_ptr(shared)));
}

/// Keep at most `PARKED_PLAYERS` paused players; release the oldest. Main thread only.
pub(super) fn park(shared: &Arc<Shared>) {
    release_clips(parked_with(shared), rune_core::time::now());
}

/// Releases every parked, paused video player other than `active` and removes `active` from
/// `PARKED` (used when `active` is starting or playing). Main thread only; call with no clip
/// locks held.
///
/// Keeping another paused `AVPlayer` + `AVPlayerItemVideoOutput` live on macOS can leave a newly
/// started video player stuck at frame 0. Each released clip retains its last presented frame on
/// its `NativeSurface`, its position, and its metadata, and recreates its `AVPlayer` on resume.
/// Actively playing clips, clips with a fresh paused seek/step, audio clips, and `active` itself
/// are left untouched.
pub(super) fn release_other_videos(active: &Arc<Shared>) {
    let now = rune_core::time::now();
    release_clips(take_other_parked_videos_inner(active, true, now), now);
}

/// Releases every parked, paused video player other than `active` while keeping `active` itself
/// registered in `PARKED` if it is already parked. Called when a different paused video scrolls
/// on screen or preloads so an off-screen video's `AVPlayer` starts async CoreMedia teardown
/// immediately (for example during a visibility dwell before `play()`) without disturbing a
/// single paused video being scrubbed or stepped on its own.
pub(super) fn release_other_videos_keeping_self(active: &Arc<Shared>) {
    let now = rune_core::time::now();
    release_clips(take_other_parked_videos_inner(active, false, now), now);
}

fn release_clips(clips: Vec<Arc<Shared>>, now: Instant) {
    for clip in clips {
        // A video's last frame stays on its surface; resuming recreates the player. Re-check
        // `evictable_with` under the clip's own locks (always `native` before `ctl`) so a
        // concurrent `play()` or paused `seek()` is never torn down mid-flight.
        let player = {
            let mut native = lock(&clip.native);
            let seek_from_play = native.player.as_ref().is_some_and(|p| p.last_seek_from_play);
            let pip = native.pip.phase();
            let mut ctl = lock(&clip.ctl);
            if !evictable_with(&ctl, seek_from_play, pip, now) {
                continue;
            }
            step(&mut ctl, Event::Parked);
            native.pending_recreates = 0;
            native.player.take()
        };
        drop(player);
    }
}

/// Removes `active` from `PARKED` and drains every other parked, currently evictable video clip
/// for release outside the pool lock. Never drops an upgraded clip owner while `PARKED` is held.
#[cfg(test)]
pub(in crate::video) fn take_other_parked_videos(active: &Arc<Shared>) -> Vec<Arc<Shared>> {
    take_other_parked_videos_inner(active, true, rune_core::time::now())
}

/// Drains every other parked, currently evictable video clip while leaving `active` parked.
#[cfg(test)]
pub(in crate::video) fn take_other_parked_videos_keeping_self(active: &Arc<Shared>) -> Vec<Arc<Shared>> {
    take_other_parked_videos_inner(active, false, rune_core::time::now())
}

fn take_other_parked_videos_inner(active: &Arc<Shared>, remove_active: bool, now: Instant) -> Vec<Arc<Shared>> {
    let mut parked = lock(&PARKED);
    if parked.is_empty() {
        return Vec::new();
    }
    let mut held = HELD.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    let mut released = Vec::new();
    parked.retain(|w| match w.upgrade() {
        Some(clip) => {
            if Arc::ptr_eq(&clip, active) {
                held.push(clip);
                #[cfg(test)]
                kept();
                return !remove_active;
            }
            if clip.kind != Kind::Video {
                let keep = match clip.ctl.try_lock() {
                    Ok(c) => !c.playing(),
                    Err(_) => true,
                };
                held.push(clip);
                #[cfg(test)]
                kept();
                return keep;
            }
            enum Action {
                Release,
                DropFromList,
                Keep,
            }
            // Match the crate lock order (`native` before `ctl`), using only `try_lock` while
            // `PARKED` is held so we never block or deadlock against a thread editing the clip.
            let action = match clip.native.try_lock() {
                Ok(native) => {
                    let seek_from_play = native.player.as_ref().is_some_and(|p| p.last_seek_from_play);
                    let pip = native.pip.phase();
                    match clip.ctl.try_lock() {
                        Ok(c) if evictable_with(&c, seek_from_play, pip, now) => Action::Release,
                        Ok(c) if c.playing() || pip.pins_player() => Action::DropFromList,
                        Ok(c) if !c.stage.has_player() => Action::DropFromList,
                        // Fresh paused seek/step or currently locked: leave parked so it is
                        // neither torn down mid-turn nor forgotten.
                        Ok(_) | Err(_) => Action::Keep,
                    }
                }
                Err(_) => Action::Keep,
            };
            let keep = match action {
                Action::Release => {
                    released.push(clip);
                    false
                }
                Action::DropFromList => {
                    held.push(clip);
                    false
                }
                Action::Keep => {
                    held.push(clip);
                    true
                }
            };
            #[cfg(test)]
            kept();
            keep
        }
        None => false,
    });
    drop(parked);
    held.clear();
    HELD.with(|slot| *slot.borrow_mut() = held);
    released
}

/// Parks `shared` and returns the clips to release: the oldest past `PARKED_PLAYERS`. A clip
/// that plays again (before its next pull unparks it) leaves the list and is never released.
pub(in crate::video) fn parked_with(shared: &Arc<Shared>) -> Vec<Arc<Shared>> {
    // A clip being edited on another thread or pinned by PiP counts as active (never evicted).
    let pinned = |clip: &Shared| {
        clip.native.try_lock().map_or(true, |n| n.pip.pins_player())
            || clip.ctl.try_lock().map_or(true, |c| c.playing())
    };
    // Every upgrade outlives PARKED: dropping the last owner here would run the clip's
    // destructor, its app waker captures possibly playing another parked clip and re-entering
    // unpark. The buffer is taken out for the pass, so it keeps its capacity and a pass over a
    // parked clip that changes nothing allocates nothing.
    let mut held = HELD.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    let mut parked = lock(&PARKED);
    parked.retain(|w| match w.upgrade() {
        Some(clip) => {
            let keep = Arc::ptr_eq(&clip, shared) || !pinned(&clip);
            held.push(clip);
            #[cfg(test)]
            kept();
            keep
        }
        None => false,
    });
    if !parked.iter().any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(shared))) {
        parked.push(Arc::downgrade(shared));
    }
    let excess = parked.len().saturating_sub(PARKED_PLAYERS);
    let released = parked.drain(..excess).filter_map(|w| w.upgrade()).collect();
    drop(parked);
    // The last owners drop here, after the lock. Empty rather than dropped, so the capacity
    // survives: a destructor that parks again on this thread gets the empty buffer.
    held.clear();
    HELD.with(|slot| *slot.borrow_mut() = held);
    released
}

thread_local! {
    /// The parking pass's upgraded owners, kept between passes so a warm redraw allocates nothing.
    static HELD: std::cell::RefCell<Vec<Arc<Shared>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Test-only: the scratch buffer's capacity, which a pass that allocates nothing leaves alone.
#[cfg(test)]
pub(in crate::video) fn held_capacity() -> usize {
    HELD.with(|slot| slot.borrow().capacity())
}

/// Test-only: runs once inside the next parking pass, while PARKED is held, so a test can drop a
/// clip's last owner at the moment the pass holds an upgrade.
#[cfg(test)]
pub(in crate::video) fn on_kept(hook: impl FnOnce() + 'static) {
    KEPT.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
thread_local! {
    static KEPT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn kept() {
    let hook = KEPT.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

/// Test-only: whether PARKED is free right now, without waiting for it.
#[cfg(test)]
pub(in crate::video) fn parked_free() -> bool {
    PARKED.try_lock().is_ok()
}
