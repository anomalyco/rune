//! Host-signal listener tracking so [`crate::Script::fire`] skips VM entry and
//! [`crate::Data::to_val`] conversion when no script listener or waiter is registered.
//!
//! Tracking wraps the plain `Signal` object returned by `prelude.signal()` at host registration
//! time so `prelude.js` and its precompiled `.psbc` blobs stay untouched (including in builds
//! without the `compiler` feature). Because `prelude.js` removes cancelled `Wait()` entries
//! inside `task.cancel` without calling a hook on the signal, `waiting` is cleared conservatively
//! when `fire` actually drains the waiter queue (never undercounting live waiters; at most one
//! extra `fire` after cancelling a `Wait()`).

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use rune_core::fx::FxHashMap;

use crate::bridge::{FnHandle, HostCtx, Val};
use crate::error::{JsError, JsResult};
use crate::handle::JsFn;

#[derive(Clone, Copy, Default)]
struct SignalState {
    connected: usize,
    once: usize,
    waiting: usize,
    fire_gen: u64,
}

impl SignalState {
    #[inline]
    fn has_listeners(self) -> bool {
        self.connected > 0 || self.once > 0 || self.waiting > 0
    }
}

/// Host-side handle to one `prelude.signal()` pair plus its live listener counters.
#[derive(Clone)]
pub(crate) struct HostSignal {
    fire: FnHandle,
    state: Rc<Cell<SignalState>>,
}

impl HostSignal {
    #[inline]
    pub(crate) fn fire(&self) -> FnHandle {
        self.fire
    }

    #[inline]
    pub(crate) fn has_listeners(&self) -> bool {
        self.state.get().has_listeners()
    }

    /// Advances `fire_gen` and clears pre-fire `once` and `waiting` counts before entering the
    /// prelude `fire` closure (which snapshots `list` before dispatching listeners and drains
    /// `waiting` afterward). `Once` listeners added during dispatch remain in the new generation,
    /// while `Wait` calls queued synchronously during dispatch are drained by the same `fire` and
    /// cleared via [`Self::clear_waiting`] once the JS call returns `Ok`.
    #[inline]
    pub(crate) fn begin_fire(&self) -> (usize, usize) {
        let mut st = self.state.get();
        let prev = (st.once, st.waiting);
        st.fire_gen = st.fire_gen.wrapping_add(1);
        st.once = 0;
        st.waiting = 0;
        self.state.set(st);
        prev
    }

    /// Clears `waiting` immediately after prelude `fire` returns `Ok`, before microtasks drain.
    ///
    /// In `prelude.js`, listener callbacks execute synchronously inside `task.spawn` before
    /// `fire` swaps `waiting = []`, so any `Wait()` registered during dispatch was already drained;
    /// waiters added later in microtask continuations (such as `Wait().then(() => ev.Wait())`) run
    /// after this call and increment `waiting` normally.
    #[inline]
    pub(crate) fn clear_waiting(&self) {
        let mut st = self.state.get();
        st.waiting = 0;
        self.state.set(st);
    }

    /// Restores pre-fire `once` and `waiting` counts conservatively if entering `fire` fails.
    #[inline]
    pub(crate) fn restore_oneshots(&self, once: usize, waiting: usize) {
        let mut st = self.state.get();
        st.once = st.once.saturating_add(once);
        st.waiting = st.waiting.saturating_add(waiting);
        self.state.set(st);
    }
}

fn wrap_subscribe(
    ctx: &mut HostCtx<'_>,
    name: &str,
    orig: JsFn,
    state: Rc<Cell<SignalState>>,
    once: bool,
) -> Val {
    ctx.new_local_fn(name, move |ctx, args| {
        let cb = args.get(0);
        let orig_fn = orig.val(ctx);
        let conn = ctx.call_fn_val(orig_fn, Val::UNDEFINED, &[cb])?;
        let mut st = state.get();
        let subscribed_gen = st.fire_gen;
        if once {
            st.once = st.once.saturating_add(1);
        } else {
            st.connected = st.connected.saturating_add(1);
        }
        state.set(st);
        if let Some(orig_disc) = ctx
            .obj_get_str(conn, "Disconnect")
            .and_then(|v| JsFn::pin(ctx, v))
        {
            let disc_state = Rc::clone(&state);
            let wrapped = ctx.new_once_local_fn("Disconnect", move |ctx, _| {
                let disc_fn = orig_disc.val(ctx);
                ctx.call_fn_val(disc_fn, Val::UNDEFINED, &[])?;
                let mut st = disc_state.get();
                if once {
                    if st.fire_gen == subscribed_gen {
                        st.once = st.once.saturating_sub(1);
                    }
                } else {
                    st.connected = st.connected.saturating_sub(1);
                }
                disc_state.set(st);
                Ok(Val::UNDEFINED)
            });
            if ctx.is_fn(wrapped) {
                ctx.obj_set_str(conn, "Disconnect", wrapped);
            }
        }
        Ok(conn)
    })
}

/// Instantiates one `prelude.signal()` pair and wraps `Connect`, `Once`, and `Wait` to maintain
/// [`HostSignal`]'s listener counters without introducing cyclic JS roots (the underlying prelude
/// closures do not reference the returned signal or connection objects).
pub(crate) fn create_host_signal(
    ctx: &mut HostCtx<'_>,
    prelude_signal: FnHandle,
) -> JsResult<(Val, HostSignal)> {
    let f = ctx.get_fn(prelude_signal);
    let pair = ctx
        .call_fn_val(f, Val::UNDEFINED, &[])
        .map_err(|e| JsError::runtime(ctx.format_val(e)))?;
    let sig = ctx
        .obj_get_str(pair, "signal")
        .ok_or_else(|| JsError::runtime("prelude signal missing"))?;
    let fire_val = ctx
        .obj_get_str(pair, "fire")
        .ok_or_else(|| JsError::runtime("prelude signal fire missing"))?;
    let fire = ctx
        .pin_fn(fire_val)
        .ok_or_else(|| JsError::runtime("prelude signal fire not callable"))?;

    let orig_connect = ctx
        .obj_get_str(sig, "Connect")
        .and_then(|v| JsFn::pin(ctx, v));
    let orig_once = ctx.obj_get_str(sig, "Once").and_then(|v| JsFn::pin(ctx, v));
    let orig_wait = ctx.obj_get_str(sig, "Wait").and_then(|v| JsFn::pin(ctx, v));
    let (Some(orig_connect), Some(orig_once), Some(orig_wait)) =
        (orig_connect, orig_once, orig_wait)
    else {
        ctx.unpin_fn(fire);
        return Err(JsError::runtime("prelude signal methods missing"));
    };

    let state = Rc::new(Cell::new(SignalState::default()));
    let connect_fn = wrap_subscribe(ctx, "Connect", orig_connect, Rc::clone(&state), false);
    let once_fn = wrap_subscribe(ctx, "Once", orig_once, Rc::clone(&state), true);
    let wait_state = Rc::clone(&state);
    let wait_fn = ctx.new_local_fn("Wait", move |ctx, _| {
        let orig_fn = orig_wait.val(ctx);
        let promise = ctx.call_fn_val(orig_fn, Val::UNDEFINED, &[])?;
        let mut st = wait_state.get();
        st.waiting = st.waiting.saturating_add(1);
        wait_state.set(st);
        Ok(promise)
    });
    if !ctx.is_fn(connect_fn) || !ctx.is_fn(once_fn) || !ctx.is_fn(wait_fn) {
        ctx.unpin_fn(fire);
        return Err(JsError::runtime("failed to wrap prelude signal methods"));
    }
    ctx.obj_set_str(sig, "Connect", connect_fn);
    ctx.obj_set_str(sig, "Once", once_fn);
    ctx.obj_set_str(sig, "Wait", wait_fn);

    Ok((sig, HostSignal { fire, state }))
}

/// Lower-bound Rust-heap bytes retained by a VM's host-signal lookup table and counter cells.
pub(crate) fn signals_retained_bytes(
    signals: &Rc<RefCell<FxHashMap<String, HostSignal>>>,
    seen_shared: &mut HashSet<usize>,
) -> usize {
    const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
    if !seen_shared.insert(Rc::as_ptr(signals) as usize) {
        return 0;
    }
    let mut bytes = RC_HEADER + std::mem::size_of::<RefCell<FxHashMap<String, HostSignal>>>();
    if let Ok(map) = signals.try_borrow() {
        bytes = bytes
            .saturating_add(
                map.capacity()
                    .saturating_mul(std::mem::size_of::<(String, HostSignal)>() + 1),
            )
            .saturating_add(map.keys().map(String::capacity).sum::<usize>())
            .saturating_add(
                map.len()
                    .saturating_mul(RC_HEADER + std::mem::size_of::<Cell<SignalState>>()),
            );
    }
    bytes
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "signal_tests.rs"]
mod tests;
