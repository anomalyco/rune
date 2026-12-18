use std::sync::Arc;

use crate::platform::web_math::islands::{SharedIslandDefaults, SharedIslandRuntime};
use crate::platform::web_math::start_web_runtime;
use crate::{App, AppSpec, Env, QuitReason, Tx, el};

use super::*;

#[test]
fn clean_lifecycle_leaves_beforeunload_unarmed_and_flushes_pagehide_once() {
    let mut lc = PageLifecycle::new(false);
    assert!(!lc.initial_before_unload());
    assert!(!lc.should_prevent_before_unload());
    assert_eq!(lc.flush_state(), FlushState::Armed);

    // Repeating false does not emit a redundant SyncBeforeUnload.
    assert_eq!(lc.step(PageLifecycleEvent::SetConfirmLeave(false)), None);

    // First pagehide flushes once; duplicate pagehide/unload and subsequent teardown do not repeat.
    assert_eq!(lc.step(PageLifecycleEvent::PageHide), Some(PageLifecycleEffect::FlushQuit));
    assert_eq!(lc.flush_state(), FlushState::Flushed);
    assert_eq!(lc.step(PageLifecycleEvent::PageHide), None);
    assert_eq!(lc.step(PageLifecycleEvent::ProgrammaticQuit), None);

    // Dispose while clean emits no beforeunload detach and locks out future events.
    assert_eq!(lc.step(PageLifecycleEvent::Dispose), None);
    assert!(lc.is_disposed());
    assert_eq!(lc.step(PageLifecycleEvent::PageShow { persisted: true }), None);
    assert_eq!(lc.step(PageLifecycleEvent::SetConfirmLeave(true)), None);
    assert_eq!(lc.step(PageLifecycleEvent::PageHide), None);
}

#[test]
fn bfcache_pageshow_persisted_rearms_flush_while_non_persisted_does_not() {
    let mut lc = PageLifecycle::new(false);
    assert_eq!(lc.step(PageLifecycleEvent::PageHide), Some(PageLifecycleEffect::FlushQuit));
    assert_eq!(lc.flush_state(), FlushState::Flushed);

    // Non-bfcache pageshow does not re-arm.
    assert_eq!(lc.step(PageLifecycleEvent::PageShow { persisted: false }), None);
    assert_eq!(lc.flush_state(), FlushState::Flushed);
    assert_eq!(lc.step(PageLifecycleEvent::PageHide), None);

    // bfcache restore (persisted == true) re-arms flush so the next pagehide fires again.
    assert_eq!(lc.step(PageLifecycleEvent::PageShow { persisted: true }), None);
    assert_eq!(lc.flush_state(), FlushState::Armed);
    assert_eq!(lc.step(PageLifecycleEvent::PageHide), Some(PageLifecycleEffect::FlushQuit));
    assert_eq!(lc.flush_state(), FlushState::Flushed);
    assert_eq!(lc.step(PageLifecycleEvent::PageHide), None);
}

#[test]
fn confirm_leave_toggles_beforeunload_and_detaches_on_dispose() {
    let mut lc = PageLifecycle::new(false);
    assert!(!lc.should_prevent_before_unload());

    assert_eq!(lc.step(PageLifecycleEvent::SetConfirmLeave(true)), Some(PageLifecycleEffect::SyncBeforeUnload(true)));
    assert!(lc.should_prevent_before_unload());
    assert_eq!(lc.step(PageLifecycleEvent::SetConfirmLeave(true)), None);

    assert_eq!(lc.step(PageLifecycleEvent::SetConfirmLeave(false)), Some(PageLifecycleEffect::SyncBeforeUnload(false)));
    assert!(!lc.should_prevent_before_unload());

    // Re-arm and dispose: Dispose must emit SyncBeforeUnload(false) to detach the listener.
    assert_eq!(lc.step(PageLifecycleEvent::SetConfirmLeave(true)), Some(PageLifecycleEffect::SyncBeforeUnload(true)));
    assert_eq!(lc.step(PageLifecycleEvent::Dispose), Some(PageLifecycleEffect::SyncBeforeUnload(false)));
    assert!(!lc.should_prevent_before_unload());
    assert_eq!(lc.step(PageLifecycleEvent::Dispose), None);
}

#[test]
fn initial_confirm_leave_arms_beforeunload_at_mount_and_programmatic_quit_guards_pagehide() {
    let mut lc = PageLifecycle::new(true);
    assert!(lc.initial_before_unload());
    assert!(lc.should_prevent_before_unload());

    assert_eq!(lc.step(PageLifecycleEvent::ProgrammaticQuit), Some(PageLifecycleEffect::FlushQuit));
    assert_eq!(lc.step(PageLifecycleEvent::PageHide), None);
    assert_eq!(lc.step(PageLifecycleEvent::Dispose), Some(PageLifecycleEffect::SyncBeforeUnload(false)));
}

#[test]
fn tx_set_confirm_leave_seeds_latches_deduplicates_and_merges_last_wins() {
    let spec = AppSpec::new("Draft", (320.0, 200.0), || (), |_, _| el());
    let app = App::new(spec).confirm_leave(true);
    assert!(app.confirm_leave);
    let wake: crate::Waker = Arc::new(|| {});
    let (mut rt, _, _, _, _) = start_web_runtime(app, (320.0, 200.0), Env::default(), wake.clone(), wake);
    assert_eq!(rt.host.confirm_leave.current(), Some(&true));
    assert_eq!(rt.host.confirm_leave.take_change(), None);

    // Repeating true deduplicates without marking stale or queuing a change.
    assert!(!rt.update_if(|_, tx| {
        tx.set_confirm_leave(true);
        false
    }));
    assert_eq!(rt.host.confirm_leave.take_change(), None);

    // Toggling to false queues one change; reverting back before take_change cancels it.
    rt.update_if(|_, tx| {
        tx.set_confirm_leave(false);
        false
    });
    assert_eq!(rt.host.confirm_leave.current(), Some(&false));
    rt.update_if(|_, tx| {
        tx.set_confirm_leave(true);
        false
    });
    assert_eq!(rt.host.confirm_leave.take_change(), None);

    // Multiple calls in one turn merge last-call-wins.
    rt.update_if(|_, tx| {
        tx.set_confirm_leave(true);
        tx.set_confirm_leave(false);
        false
    });
    assert_eq!(rt.host.confirm_leave.take_change(), Some(&false));
    assert_eq!(rt.host.confirm_leave.take_change(), None);

    // Tx merge preserves last call and ignores untouched Tx::default().
    let mut base = Tx::default();
    base.set_confirm_leave(true);
    let mut later = Tx::default();
    later.set_confirm_leave(false);
    crate::runtime::action::merge(&mut base, later);
    assert_eq!(base.cold().and_then(|cold| cold.confirm_leave), Some(false));
    crate::runtime::action::merge(&mut base, Tx::default());
    assert_eq!(base.cold().and_then(|cold| cold.confirm_leave), Some(false));
}

#[test]
fn shared_island_runtime_runs_on_quit_with_scoped_quitting_and_clears_after() {
    #[derive(Default)]
    struct FlushStateLog {
        flushes: u32,
        saw_quitting: Vec<(bool, Option<QuitReason>)>,
    }

    let spec = AppSpec::new("Draft", (320.0, 200.0), FlushStateLog::default, |_, _| el());
    let app = App::new(spec).confirm_leave(true).on_quit(|s, tx| {
        s.flushes += 1;
        s.saw_quitting.push((crate::quitting(), crate::quit_reason()));
        tx.set_confirm_leave(false);
    });
    let on_quit = app.on_quit;
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = start_web_runtime(app, (320.0, 200.0), Env::default(), wake.clone(), wake);
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false, inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let mut primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    )
    .with_on_quit(on_quit);

    assert!(!crate::quitting());
    assert!(primary.run_on_quit());
    // Scoped quit clears on return so a bfcache-restored page is not stuck in quitting().
    assert!(!crate::quitting());
    assert_eq!(crate::quit_reason(), None);

    let state = primary.state.borrow();
    assert_eq!(state.flushes, 1);
    assert_eq!(state.saw_quitting, vec![(true, Some(QuitReason::User))]);
    drop(state);
    assert_eq!(primary.rt_mut().host.confirm_leave.take_change(), Some(&false));

    // Sibling islands do not inherit primary's on_quit hook (preventing duplicate flushes).
    let sibling_spec = crate::WebIsland::new("side", |_, _| el());
    let mut sibling = primary.spawn_sibling(&sibling_spec, (200.0, 100.0), Env::default(), Arc::new(|| {}));
    assert!(!sibling.run_on_quit());
    assert_eq!(primary.state.borrow().flushes, 1);
}
