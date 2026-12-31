//! Headless draining for [`AppHandle::update_window`](crate::AppHandle::update_window) and
//! [`Tx::in_window`](crate::Tx::in_window).

use crate::runtime::Runtime;

use super::HeadlessSharedPriv;

/// Drains queued [`AppHandle::update_window`](crate::AppHandle::update_window) /
/// [`AppHandle::update_window_if`](crate::AppHandle::update_window_if) closures for every live
/// headless secondary window in FIFO order. Returns `true` when at least one closure ran.
#[inline(never)]
pub(super) fn drain_secondary_updates<S: 'static>(rt: &mut Runtime<S>) -> bool {
    let mut ran = false;
    let mut idx = 0;
    loop {
        let Some(updates) = rt
            .headless_host()
            .and_then(|h| h.windows.get(idx))
            .map(|w| w.shared.take_updates())
        else {
            break;
        };
        if !updates.is_empty() {
            ran = true;
            rt.with_secondary_index(idx, true, |w| {
                for f in updates {
                    let _ = w.update_if(f);
                }
            });
        }
        idx += 1;
    }
    ran
}

/// Drains one pass of queued [`Tx::in_window`](crate::Tx::in_window) callbacks across the primary
/// runtime and all headless secondary windows, delivering each to its target window without
/// re-entering `drain_headless_shared_windows` (so the outer `MAX_DRAIN_PASSES` loop bounds
/// chained cross-window calls). Returns `true` when at least one callback was delivered.
#[inline(never)]
pub(super) fn drain_pending_window_txs<S: 'static>(rt: &mut Runtime<S>) -> bool {
    let mut batch = std::mem::take(&mut rt.core_mut().host.pending_window_txs);
    if let Some(host) = rt.headless_host_mut() {
        for win in &mut host.windows {
            if !win.core.host.pending_window_txs.is_empty() {
                batch.append(&mut win.core.host.pending_window_txs);
            }
        }
    }
    if batch.is_empty() {
        return false;
    }
    let primary_key = rt.core().window_key().unwrap_or("main").to_owned();
    let mut delivered = false;
    for req in batch {
        let key = req.key();
        if key.is_empty() {
            continue;
        }
        let Some(f) = req.take() else { continue };
        if key == primary_key && !rt.window_closed() {
            if !rt.quitted() {
                run_tx_without_drain(rt, f);
                delivered = true;
            }
        } else if let Some(idx) = rt
            .headless_host()
            .and_then(|h| h.windows.iter().position(|w| w.key == key))
        {
            rt.with_secondary_index(idx, true, |w| {
                let _ = w.update_if(move |_, tx| {
                    f(tx);
                    false
                });
            });
            delivered = true;
        }
    }
    delivered
}

#[inline(never)]
fn run_tx_without_drain<S: 'static>(rt: &mut Runtime<S>, f: Box<dyn FnOnce(&mut crate::Tx)>) {
    let mut f = Some(f);
    let _ = rt.with_scoped_driver(|core, app| {
        crate::runtime::shared_state::update_app_unscoped_dyn(
            core,
            app,
            &mut |_, tx| {
                if let Some(f) = f.take() {
                    f(tx);
                }
                false
            },
            false,
        )
    });
}
