//! Host-level interactive quit cleanup: starting, polling and aborting the shared barrier.

use super::*;

/// Outcome returned by the host-level quit-cleanup helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CleanupStep {
    /// Stay in the event loop waiting for outstanding tokens or the shared deadline (or no-op).
    KeepRunning,
    /// Cleanup completed, timed out, was skipped, or was cut short by `SessionEnd`: exit now.
    ExitNow { after: crate::quit::After, terminate_open: bool },
}

/// Collects `(slot, max_timeout)` for every host still in `hosts` with `App::on_quit_cleanup`
/// registered (including a last main window that closed this turn).
#[doc(hidden)] pub fn collect_quit_cleanup_hooks(
    hosts: &[Option<Box<dyn AnyHost>>],
) -> (Vec<usize>, std::time::Duration) {
    let mut slots = Vec::new();
    let mut max_timeout = std::time::Duration::ZERO;
    for (slot, host) in hosts.iter().enumerate() {
        if let Some(host) = host.as_deref()
            && let Some(timeout) = host.quit_cleanup_timeout()
        {
            slots.push(slot);
            max_timeout = max_timeout.max(timeout);
        }
    }
    (slots, max_timeout)
}

fn finish_cleanup_effects(
    driver: &mut crate::quit::cleanup::CleanupDriver,
    effects: crate::machine::Effects<crate::quit::cleanup::CleanupEffect>,
) -> CleanupStep {
    use crate::quit::cleanup::{CleanupEffect, CleanupOutcome, CleanupState};
    let mut step = CleanupStep::KeepRunning;
    for effect in effects {
        match effect {
            CleanupEffect::CloseBarrier => driver.close_barrier(),
            CleanupEffect::ExitNow { after, terminate_open } => {
                match driver.state {
                    CleanupState::Done { outcome: CleanupOutcome::Completed, .. } => {
                        crate::marks::mark("quit.cleanup.done");
                    }
                    CleanupState::Done { outcome: CleanupOutcome::TimedOut, .. } => {
                        crate::marks::mark("quit.cleanup.timeout");
                    }
                    CleanupState::Done { outcome: CleanupOutcome::SessionEnd, .. } => {
                        crate::marks::mark("quit.cleanup.session_end");
                    }
                    _ => {}
                }
                step = CleanupStep::ExitNow { after, terminate_open };
            }
            CleanupEffect::DispatchHooks { .. } | CleanupEffect::ArmDeadline { .. } => {}
        }
    }
    step
}

/// Whether interactive quit cleanup should vanish windows up front (for hosts not opted into
/// `keep_visible_during_quit_cleanup`): always on OS `SessionEnd` and normal exits, and deferred
/// when `fast_exit_hide_after_last(true)` keeps pixels on screen through `fast_exit`'s `last`.
#[doc(hidden)] pub const fn hide_early_for_quit_cleanup(
    session_end: bool,
    fast_exit: bool,
    hide_after_last: bool,
) -> bool {
    session_end || exit::hide_before_quit_hooks(fast_exit, hide_after_last)
}

/// Starts or joins an interactive quit cleanup phase across `hosts`.
///
/// Guarantees `on_quit` runs once before any `on_quit_cleanup` hook, hides every window unless it
/// opted into `keep_visible_during_quit_cleanup` (or `fast_exit_hide_after_last(true)` is armed),
/// hands each registered hook a `QuitCleanup` token backed by one shared barrier and one bounded
/// deadline (`max` of registered timeouts), skips cleanup on `QuitReason::SessionEnd` or when
/// zero hooks exist, and coalesces repeated quit requests without re-running hooks or extending
/// the deadline.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn begin_quit_cleanup_hosts(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    driver: &mut crate::quit::cleanup::CleanupDriver,
    after: crate::quit::After,
    reason: crate::QuitReason,
    terminate_open: bool,
    now: crate::time::Instant,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
    run_cleanup: impl FnMut(&mut dyn AnyHost, crate::QuitCleanup),
) -> CleanupStep {
    let hide_early = hide_early_for_quit_cleanup(
        reason.is_session_end(),
        crate::quit::fast_exit_hook().is_some(),
        crate::quit::fast_exit_hides_after_last(),
    );
    begin_quit_cleanup_hosts_with_hide(
        hosts,
        driver,
        after,
        reason,
        terminate_open,
        hide_early,
        now,
        wake,
        send,
        run_cleanup,
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn begin_quit_cleanup_hosts_with_hide(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    driver: &mut crate::quit::cleanup::CleanupDriver,
    after: crate::quit::After,
    reason: crate::QuitReason,
    terminate_open: bool,
    hide_early: bool,
    now: crate::time::Instant,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    mut send: impl FnMut(crate::quit::Event) -> Vec<crate::quit::Effect>,
    mut run_cleanup: impl FnMut(&mut dyn AnyHost, crate::QuitCleanup),
) -> CleanupStep {
    use crate::quit::cleanup::{CleanupBarrier, CleanupEffect, CleanupEvent};
    use crate::quit::{Effect, Event};

    let (slots, max_timeout) = collect_quit_cleanup_hooks(hosts);
    let effects = driver.send(CleanupEvent::Start {
        hook_count: slots.len(),
        timeout: max_timeout,
        reason,
        after,
        terminate_open,
        now,
    });
    let mut dispatch_attempt = None;
    let mut immediate_exit = None;
    for effect in effects {
        match effect {
            CleanupEffect::DispatchHooks { attempt } => dispatch_attempt = Some(attempt),
            CleanupEffect::CloseBarrier => driver.close_barrier(),
            CleanupEffect::ExitNow { after, terminate_open } => {
                immediate_exit = Some((after, terminate_open));
            }
            CleanupEffect::ArmDeadline { .. } => {}
        }
    }
    let Some(attempt) = dispatch_attempt else {
        // Either skipped (0 hooks / SessionEnd), coalesced into an active quit, or cut short by
        // a mid-cleanup SessionEnd.
        if immediate_exit.is_some() && hide_early {
            let mut hid = false;
            for host in hosts.iter_mut().flatten() {
                host.vanish();
                hid = true;
            }
            if hid { super::exit::flush_hidden_windows(); }
            crate::marks::mark("quit.hidden");
        }
        for effect in send(Event::Start { ending: false, after, reason }) {
            if effect == Effect::RunHooks {
                for host in hosts.iter_mut().flatten() {
                    host.quit_hook();
                }
                crate::marks::mark("quit.hooks");
                send(Event::HooksRan);
            }
        }
        return match immediate_exit {
            Some((after, terminate_open)) => CleanupStep::ExitNow { after, terminate_open },
            None => CleanupStep::KeepRunning,
        };
    };

    let mut hid = false;
    for host in hosts.iter_mut().flatten() {
        host.cancel_menus();
        if hide_early && !host.keep_visible_during_quit_cleanup() {
            host.vanish();
            hid = true;
        }
    }
    if hide_early {
        if hid { super::exit::flush_hidden_windows(); }
        crate::marks::mark("quit.hidden");
    }
    for effect in send(Event::Start { ending: false, after, reason }) {
        if effect == Effect::RunHooks {
            for host in hosts.iter_mut().flatten() {
                host.quit_hook();
            }
            crate::marks::mark("quit.hooks");
            send(Event::HooksRan);
        }
    }

    let barrier = CleanupBarrier::new(slots.len(), wake);
    let tokens = barrier.tokens(slots.len());
    driver.set_barrier(Arc::clone(&barrier));
    crate::marks::mark("quit.cleanup.start");
    for (slot, token) in slots.into_iter().zip(tokens) {
        if let Some(Some(host)) = hosts.get_mut(slot) {
            run_cleanup(&mut **host, token);
        }
    }
    let remaining = barrier.remaining();
    let post = driver.send(CleanupEvent::HooksDispatched {
        attempt,
        remaining,
        now,
    });
    finish_cleanup_effects(driver, post)
}

/// Polls an active quit cleanup phase against remaining tokens and `now`.
#[doc(hidden)] pub fn poll_quit_cleanup_hosts(
    driver: &mut crate::quit::cleanup::CleanupDriver,
    now: crate::time::Instant,
) -> CleanupStep {
    let effects = driver.poll(now);
    finish_cleanup_effects(driver, effects)
}

/// Cuts an active interactive quit cleanup phase short for an OS `QuitReason::SessionEnd`.
#[doc(hidden)] pub fn abort_quit_cleanup_hosts(
    driver: &mut crate::quit::cleanup::CleanupDriver,
) -> CleanupStep {
    let effects = driver.send(crate::quit::cleanup::CleanupEvent::SessionEnd);
    finish_cleanup_effects(driver, effects)
}
