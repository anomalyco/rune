//! Pure planning, multi-window ownership, and reentrancy-safe reconciliation for Win32 cursor
//! clipping (`ClipCursor`) and thread-wide cursor hiding (`ShowCursor`).

use std::cell::Cell;
use std::io;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use rune_win32::Win32::Foundation::{HWND, RECT};
use rune_win32::Win32::UI::WindowsAndMessaging::ShowCursor;

use super::{CursorFlags, WindowState};
use crate::win32::{WindowArea, get_cursor_clip, get_cursor_position, set_cursor_clip};

/// Upper bound on reconciliation iterations under pathological reentrant state churn.
const MAX_RECONCILE_ITERS: usize = 8;

static NEXT_CLIP_OWNER_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_CLIP_REGISTRY: ClipOwnerRegistry = ClipOwnerRegistry::new();

thread_local! {
    static THREAD_HIDE_COUNT: Cell<usize> = const { Cell::new(0) };
    static HELD_CLIP_REGISTRY: Cell<usize> = const { Cell::new(0) };
}

/// Screen-space `(left, top, right, bottom)` rectangle tuple for Win32 cursor clip tracking.
pub(crate) type RectTuple = (i32, i32, i32, i32);

/// Pure OS cursor synchronization plan derived from window state and an OS snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OsCursorSyncPlan {
    pub(crate) next_clip: Option<RectTuple>,
    pub(crate) release_prior_clip: Option<RectTuple>,
    pub(crate) set_hidden: Option<bool>,
}

/// Allocates a unique non-zero clip-ownership token for a window's `MouseProperties`.
#[inline]
pub(crate) fn next_clip_owner_id() -> u64 {
    let mut id = NEXT_CLIP_OWNER_ID.fetch_add(1, Ordering::Relaxed);
    while id == 0 {
        id = NEXT_CLIP_OWNER_ID.fetch_add(1, Ordering::Relaxed);
    }
    id
}

/// Returns the process-global Win32 `ClipCursor` ownership registry.
#[inline]
pub(crate) fn active_clip_registry() -> &'static ClipOwnerRegistry {
    &ACTIVE_CLIP_REGISTRY
}

#[derive(Clone, Copy)]
struct ClipOwnerState {
    owner: u64,
    seq: u64,
    rect: Option<RectTuple>,
}

struct ClipLockGuard<'a> {
    prev: usize,
    _guard: Option<MutexGuard<'a, ()>>,
}

impl Drop for ClipLockGuard<'_> {
    fn drop(&mut self) {
        HELD_CLIP_REGISTRY.with(|held| held.set(self.prev));
    }
}

/// Serializes cross-thread `ClipCursor` ownership transitions while remaining safe against
/// same-thread reentrancy.
pub(crate) struct ClipOwnerRegistry {
    op_lock: Mutex<()>,
    state: Mutex<ClipOwnerState>,
}

impl ClipOwnerRegistry {
    pub(crate) const fn new() -> Self {
        Self {
            op_lock: Mutex::new(()),
            state: Mutex::new(ClipOwnerState { owner: 0, seq: 0, rect: None }),
        }
    }

    #[inline]
    pub(crate) fn owner(&self) -> u64 {
        self.snapshot().owner
    }

    #[inline]
    fn snapshot(&self) -> ClipOwnerState {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    fn set_owner(&self, owner: u64, rect: RectTuple) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.owner = owner;
        s.rect = Some(rect);
        s.seq = s.seq.wrapping_add(1);
    }

    #[inline]
    fn clear_if_matching(&self, owner: u64, expected_seq: u64) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.owner == owner && s.seq == expected_seq {
            s.owner = 0;
            s.rect = None;
            s.seq = s.seq.wrapping_add(1);
            true
        } else {
            false
        }
    }

    fn lock_reentrant(&self) -> ClipLockGuard<'_> {
        let key = ptr::from_ref(self) as usize;
        let prev = HELD_CLIP_REGISTRY.with(Cell::get);
        let guard = if prev == key {
            None
        } else {
            Some(self.op_lock.lock().unwrap_or_else(|e| e.into_inner()))
        };
        HELD_CLIP_REGISTRY.with(|held| held.set(key));
        ClipLockGuard { prev, _guard: guard }
    }
}

/// Updates a thread-local `ShowCursor` hide refcount by `delta` (`+1` or `-1`), invoking
/// `set_hidden(true)` only on `0 -> 1` and `set_hidden(false)` only on `1 -> 0`.
#[inline]
pub(crate) fn adjust_hide_counter(
    counter: &Cell<usize>,
    delta: i8,
    mut set_hidden: impl FnMut(bool),
) {
    if delta > 0 {
        let prev = counter.get();
        counter.set(prev.saturating_add(1));
        if prev == 0 {
            set_hidden(true);
        }
    } else if delta < 0 {
        let prev = counter.get();
        if prev > 0 {
            counter.set(prev - 1);
            if prev == 1 {
                set_hidden(false);
            }
        }
    }
}

/// Abstract OS hooks for cursor sync so deterministic unit tests can inject failures and
/// same-thread reentrancy without mutating the host desktop's `ClipCursor` or `ShowCursor`.
pub(crate) trait OsCursorOps {
    fn get_client_rect(&self) -> io::Result<RectTuple>;
    fn get_cursor_pos(&self) -> io::Result<(i32, i32)>;
    fn get_cursor_clip(&self) -> io::Result<RectTuple>;
    fn set_cursor_clip(&self, rect: Option<RectTuple>) -> io::Result<()>;
    fn adjust_thread_hide(&self, delta: i8);
}

/// Live Win32 implementation of [`OsCursorOps`]. Pass `None` during teardown to guarantee zero
/// `HWND` queries.
pub(crate) struct Win32CursorOps {
    window: Option<HWND>,
}

impl Win32CursorOps {
    #[inline]
    pub(crate) fn new(window: Option<HWND>) -> Self {
        Self { window }
    }
}

impl OsCursorOps for Win32CursorOps {
    fn get_client_rect(&self) -> io::Result<RectTuple> {
        let hwnd = self.window.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        WindowArea::Inner.get_rect(hwnd).map(rect_to_tuple)
    }

    fn get_cursor_pos(&self) -> io::Result<(i32, i32)> {
        get_cursor_position().map(|p| (p.x, p.y))
    }

    fn get_cursor_clip(&self) -> io::Result<RectTuple> {
        get_cursor_clip().map(rect_to_tuple)
    }

    fn set_cursor_clip(&self, rect: Option<RectTuple>) -> io::Result<()> {
        set_cursor_clip(rect.map(tuple_to_rect))
    }

    fn adjust_thread_hide(&self, delta: i8) {
        adjust_current_thread_hide(delta, apply_thread_cursor_hidden);
    }
}

/// Updates the calling thread's `ShowCursor` hide refcount by `delta` (`+1` or `-1`), invoking
/// `set_hidden` only on `0 -> 1` and `1 -> 0` transitions with no process-global gating.
#[inline]
pub(crate) fn adjust_current_thread_hide(delta: i8, set_hidden: impl FnMut(bool)) {
    THREAD_HIDE_COUNT.with(|counter| adjust_hide_counter(counter, delta, set_hidden));
}

/// Drives Win32's per-thread `ShowCursor` display counter directly so separate UI threads maintain
/// independent cursor visibility without a process-global suppression flag.
fn apply_thread_cursor_hidden(hidden: bool) {
    if hidden {
        // SAFETY: `ShowCursor` takes a `BOOL` and decrements the calling thread's display counter.
        unsafe {
            while ShowCursor(0) >= 0 {}
        }
    } else {
        // SAFETY: `ShowCursor` takes a `BOOL` and increments the calling thread's display counter.
        unsafe {
            while ShowCursor(1) < 0 {}
        }
    }
}

#[inline]
fn rect_to_tuple(rect: RECT) -> RectTuple {
    (rect.left, rect.top, rect.right, rect.bottom)
}

#[inline]
fn tuple_to_rect((left, top, right, bottom): RectTuple) -> RECT {
    RECT { left, top, right, bottom }
}

/// Overflow-free midpoint of `[lo, hi)` (`hi > lo`), clamped into `[lo, hi - 1]`.
///
/// Uses `i64` arithmetic so negative 1x1 spans such as `[-1, 0)` resolve to `-1` rather than
/// truncating toward zero to `0`, and extreme `i32` ranges cannot overflow.
#[inline]
fn rect_axis_center(lo: i32, hi: i32) -> i32 {
    let span = i64::from(hi) - i64::from(lo);
    (i64::from(lo) + span / 2).clamp(i64::from(lo), i64::from(hi) - 1) as i32
}

/// Computes the next Win32 `ClipCursor` and `ShowCursor` transition without calling OS APIs.
pub(crate) fn plan_os_cursor_sync(
    flags: CursorFlags,
    can_own_clip: bool,
    can_hide_cursor: bool,
    prior_clip: Option<RectTuple>,
    prior_hidden: bool,
    client_rect: Option<RectTuple>,
    cursor_pos: Option<(i32, i32)>,
) -> OsCursorSyncPlan {
    let want_clip = can_own_clip && flags.contains(CursorFlags::GRABBED);
    let next_clip = want_clip.then_some(client_rect).flatten().and_then(|(l, t, r, b)| {
        if r <= l || b <= t {
            return None;
        }
        let center = (rect_axis_center(l, r), rect_axis_center(t, b));
        if flags.contains(CursorFlags::LOCKED) {
            let (raw_x, raw_y) = cursor_pos.unwrap_or(center);
            let px = raw_x.clamp(l, r - 1);
            let py = raw_y.clamp(t, b - 1);
            Some((px, py, px + 1, py + 1))
        } else if flags.contains(CursorFlags::HIDDEN) {
            Some((center.0, center.1, center.0 + 1, center.1 + 1))
        } else {
            Some((l, t, r, b))
        }
    });
    let release_prior_clip = if next_clip.is_none() { prior_clip } else { None };
    let want_hidden =
        can_hide_cursor && flags.contains(CursorFlags::IN_WINDOW | CursorFlags::HIDDEN);
    let set_hidden = (want_hidden != prior_hidden).then_some(want_hidden);
    OsCursorSyncPlan { next_clip, release_prior_clip, set_hidden }
}

#[derive(Clone, Copy)]
struct CursorSyncSnapshot {
    generation: u64,
    owner_id: u64,
    destroyed: bool,
    flags: CursorFlags,
    can_own_clip: bool,
    can_hide: bool,
    prior_clip: Option<RectTuple>,
    prior_hidden: bool,
}

enum ClipOutcome {
    Unchanged,
    Applied(RectTuple),
    Released,
}

#[inline]
fn outcome_for_owner(active_owner: u64, owner_id: u64) -> ClipOutcome {
    if active_owner == owner_id { ClipOutcome::Unchanged } else { ClipOutcome::Released }
}

/// Re-applies the active owner's clip if a reentrant operation changed ownership while an outer
/// `ClipCursor` call was in flight (and may have overwritten it on return).
///
/// If a restored clip is itself released during reentrancy, clears it only while the OS clip still
/// matches `rect` and no newer owner has claimed it. Bounded by `MAX_RECONCILE_ITERS`.
fn restore_superseded_clip(
    registry: &ClipOwnerRegistry,
    ops: &dyn OsCursorOps,
    mut observed: ClipOwnerState,
) -> ClipOwnerState {
    for _ in 0..MAX_RECONCILE_ITERS {
        let Some(rect) = observed.rect else {
            break;
        };
        if observed.owner == 0 || ops.set_cursor_clip(Some(rect)).is_err() {
            break;
        }
        let next = registry.snapshot();
        if next.seq == observed.seq {
            return next;
        }
        if next.owner == 0 {
            let still_ours = ops.get_cursor_clip().ok() == Some(rect);
            let after_get = registry.snapshot();
            if still_ours && after_get.seq == next.seq {
                crate::win32::ignore(ops.set_cursor_clip(None));
                observed = registry.snapshot();
                continue;
            }
            observed = after_get;
            continue;
        }
        observed = next;
    }
    observed
}

fn execute_clip_plan(
    owner_id: u64,
    prior_clip: Option<RectTuple>,
    plan: OsCursorSyncPlan,
    is_destroy: bool,
    registry: &ClipOwnerRegistry,
    ops: &dyn OsCursorOps,
) -> (io::Result<()>, ClipOutcome) {
    if let Some(next) = plan.next_clip {
        let _lock = registry.lock_reentrant();
        let before = registry.snapshot();
        if before.owner == owner_id && prior_clip == Some(next) {
            let matches = ops.get_cursor_clip().ok() == Some(next);
            let mid = registry.snapshot();
            if matches && mid.owner == owner_id && mid.seq == before.seq {
                return (Ok(()), ClipOutcome::Unchanged);
            }
            if mid.seq != before.seq && mid.owner != 0 && mid.owner != owner_id {
                return (Ok(()), ClipOutcome::Released);
            }
        }
        let seq_before = registry.snapshot().seq;
        return match ops.set_cursor_clip(Some(next)) {
            Ok(()) => {
                let after = registry.snapshot();
                if after.seq == seq_before || after.owner == 0 {
                    registry.set_owner(owner_id, next);
                    (Ok(()), ClipOutcome::Applied(next))
                } else {
                    let final_state = restore_superseded_clip(registry, ops, after);
                    (Ok(()), outcome_for_owner(final_state.owner, owner_id))
                }
            }
            Err(err) => {
                let outcome = if prior_clip.is_some() && registry.owner() != owner_id {
                    ClipOutcome::Released
                } else {
                    ClipOutcome::Unchanged
                };
                (Err(err), outcome)
            }
        };
    }
    let Some(prev) = plan.release_prior_clip else {
        return (Ok(()), ClipOutcome::Unchanged);
    };
    let _lock = registry.lock_reentrant();
    let before = registry.snapshot();
    if before.owner != owner_id {
        return (Ok(()), ClipOutcome::Released);
    }
    let actual = ops.get_cursor_clip();
    let mid = registry.snapshot();
    if mid.owner != owner_id || mid.seq != before.seq {
        return (Ok(()), outcome_for_owner(mid.owner, owner_id));
    }
    if let Ok(actual) = actual
        && actual != prev
    {
        registry.clear_if_matching(owner_id, before.seq);
        return (Ok(()), ClipOutcome::Released);
    }
    match ops.set_cursor_clip(None) {
        Ok(()) => {
            if registry.clear_if_matching(owner_id, before.seq) {
                return (Ok(()), ClipOutcome::Released);
            }
            let after = restore_superseded_clip(registry, ops, registry.snapshot());
            (Ok(()), outcome_for_owner(after.owner, owner_id))
        }
        Err(err) if is_destroy => {
            registry.clear_if_matching(owner_id, before.seq);
            (Err(err), outcome_for_owner(registry.owner(), owner_id))
        }
        Err(err) => (Err(err), outcome_for_owner(registry.owner(), owner_id)),
    }
}

/// Applies cursor clip and visibility changes outside the `WindowState` mutex, then loops if
/// `os_cursor_gen` changed while the OS call was in flight (capped at `MAX_RECONCILE_ITERS`).
///
/// Clip failures never skip `ShowCursor` restoration; the latest clip error (if any) is returned
/// once reconciliation finishes.
pub(crate) fn reconcile_os_cursor<O: OsCursorOps>(
    state: &Mutex<WindowState>,
    registry: &ClipOwnerRegistry,
    ops: &O,
) -> io::Result<()> {
    reconcile_os_cursor_dyn(state, registry, ops)
}

#[inline(never)]
fn reconcile_os_cursor_dyn(
    state: &Mutex<WindowState>,
    registry: &ClipOwnerRegistry,
    ops: &dyn OsCursorOps,
) -> io::Result<()> {
    let mut last_clip_res: io::Result<()> = Ok(());
    for _ in 0..MAX_RECONCILE_ITERS {
        let snap = {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let destroyed = guard.mouse.os_cursor_destroyed;
            CursorSyncSnapshot {
                generation: guard.mouse.os_cursor_gen,
                owner_id: guard.mouse.os_clip_owner_id,
                destroyed,
                flags: if destroyed { CursorFlags::empty() } else { guard.mouse.cursor_flags() },
                can_own_clip: !destroyed && guard.can_own_cursor_clip(),
                can_hide: !destroyed && guard.can_hide_cursor(),
                prior_clip: guard.mouse.os_clip_rect,
                prior_hidden: guard.mouse.os_hidden_applied,
            }
        };

        let want_clip = snap.can_own_clip && snap.flags.contains(CursorFlags::GRABBED);
        let (clip_res, clip_outcome) = if want_clip {
            match ops.get_client_rect() {
                Ok(rect) => {
                    let cursor_pos = if snap.flags.contains(CursorFlags::LOCKED) {
                        ops.get_cursor_pos().ok()
                    } else {
                        None
                    };
                    let plan = plan_os_cursor_sync(
                        snap.flags,
                        snap.can_own_clip,
                        snap.can_hide,
                        snap.prior_clip,
                        snap.prior_hidden,
                        Some(rect),
                        cursor_pos,
                    );
                    execute_clip_plan(snap.owner_id, snap.prior_clip, plan, false, registry, ops)
                }
                Err(err) => (Err(err), ClipOutcome::Unchanged),
            }
        } else {
            let plan = plan_os_cursor_sync(
                snap.flags,
                snap.can_own_clip,
                snap.can_hide,
                snap.prior_clip,
                snap.prior_hidden,
                None,
                None,
            );
            execute_clip_plan(snap.owner_id, snap.prior_clip, plan, snap.destroyed, registry, ops)
        };
        last_clip_res = clip_res;

        let (hidden_delta, gen_after_clip) = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            match clip_outcome {
                ClipOutcome::Unchanged => {}
                ClipOutcome::Applied(next) => {
                    guard.mouse.os_clip_rect = (registry.owner() == snap.owner_id).then_some(next);
                }
                ClipOutcome::Released => {
                    if guard.mouse.os_clip_rect == snap.prior_clip
                        || registry.owner() != snap.owner_id
                    {
                        guard.mouse.os_clip_rect = None;
                    }
                }
            }
            let destroyed_now = guard.mouse.os_cursor_destroyed;
            let want_hidden = !destroyed_now
                && guard.can_hide_cursor()
                && guard.mouse.cursor_flags().contains(CursorFlags::IN_WINDOW | CursorFlags::HIDDEN);
            let delta = match (want_hidden, guard.mouse.os_hidden_applied) {
                (true, false) => {
                    guard.mouse.os_hidden_applied = true;
                    1
                }
                (false, true) => {
                    guard.mouse.os_hidden_applied = false;
                    -1
                }
                _ => 0,
            };
            (delta, guard.mouse.os_cursor_gen)
        };

        if hidden_delta != 0 {
            ops.adjust_thread_hide(hidden_delta);
        }

        let current_gen = if hidden_delta != 0 {
            state.lock().unwrap_or_else(|e| e.into_inner()).mouse.os_cursor_gen
        } else {
            gen_after_clip
        };
        if current_gen == snap.generation {
            return last_clip_res;
        }
    }
    last_clip_res
}

/// Mutates `cursor_flags` under `state`, reconciles OS cursor state via `ops` outside the lock,
/// and rolls back `GRABBED | LOCKED` bits if no newer generation ran and the clip step failed.
pub(crate) fn set_cursor_flags_with_ops<F, O>(
    state: &Mutex<WindowState>,
    registry: &ClipOwnerRegistry,
    ops: &O,
    f: F,
) -> io::Result<()>
where
    F: FnOnce(&mut CursorFlags),
    O: OsCursorOps,
{
    let mut f = Some(f);
    set_cursor_flags_with_ops_dyn(state, registry, ops, &mut |flags| {
        if let Some(f) = f.take() {
            f(flags);
        }
    })
}

#[inline(never)]
fn set_cursor_flags_with_ops_dyn(
    state: &Mutex<WindowState>,
    registry: &ClipOwnerRegistry,
    ops: &dyn OsCursorOps,
    f: &mut dyn FnMut(&mut CursorFlags),
) -> io::Result<()> {
    let (old, new, generation, needs_sync) = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.mouse.os_cursor_destroyed {
            let pending = guard.mouse.os_clip_rect.is_some() || guard.mouse.os_hidden_applied;
            if pending {
                guard.mouse.bump_os_cursor_gen();
            }
            (CursorFlags::empty(), CursorFlags::empty(), guard.mouse.os_cursor_gen, pending)
        } else {
            let old = guard.mouse.cursor_flags;
            f(&mut guard.mouse.cursor_flags);
            let new = guard.mouse.cursor_flags;
            let generation = guard.mouse.bump_os_cursor_gen();
            let needs_sync = new.intersects(CursorFlags::GRABBED | CursorFlags::HIDDEN)
                || guard.mouse.os_clip_rect.is_some()
                || guard.mouse.os_hidden_applied;
            (old, new, generation, needs_sync)
        }
    };
    if !needs_sync {
        return Ok(());
    }
    if let Err(err) = reconcile_os_cursor_dyn(state, registry, ops) {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.mouse.os_cursor_destroyed
            && guard.mouse.os_cursor_gen == generation
            && guard.mouse.cursor_flags == new
        {
            let grab_mask = CursorFlags::GRABBED | CursorFlags::LOCKED;
            guard.mouse.cursor_flags = (new & !grab_mask) | (old & grab_mask);
        }
        return Err(err);
    }
    Ok(())
}

/// Marks a window destroyed, clears desired cursor flags, bumps `os_cursor_gen`, and releases any
/// currently tracked clip or hide contribution via `ops` without querying an `HWND`.
pub(crate) fn release_for_destroy_with_ops<O: OsCursorOps>(
    state: &Mutex<WindowState>,
    registry: &ClipOwnerRegistry,
    ops: &O,
) {
    release_for_destroy_with_ops_dyn(state, registry, ops);
}

#[inline(never)]
fn release_for_destroy_with_ops_dyn(
    state: &Mutex<WindowState>,
    registry: &ClipOwnerRegistry,
    ops: &dyn OsCursorOps,
) {
    let needs_sync = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.mouse.os_cursor_destroyed = true;
        guard.mouse.cursor_flags = CursorFlags::empty();
        guard.mouse.bump_os_cursor_gen();
        guard.mouse.os_clip_rect.is_some() || guard.mouse.os_hidden_applied
    };
    if needs_sync {
        crate::win32::ignore(reconcile_os_cursor_dyn(state, registry, ops));
    }
}
