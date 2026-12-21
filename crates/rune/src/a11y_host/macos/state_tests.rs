use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use crate::a11y::AccessibilityLink;
use crate::{Cx, El, Env, Runtime, col, row, text};

fn sample_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(320.0, 200.0).child(
        row()
            .key("ok")
            .role("button")
            .focusable(true)
            .on_press(|_: &mut ()| {})
            .child(text("OK")),
    )
}

fn make_rt() -> Runtime<()> {
    let mut rt = Runtime::new((), sample_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn screen_reader_active_tracks_voiceover_only() {
    let registry = AppAxRegistry::new();
    assert!(!registry.is_active());
    assert!(!registry.screen_reader_active());

    // Neither AXManualAccessibility nor AXEnhancedUserInterface sets screen_reader_active,
    // while both keep the accessibility tree active.
    registry.set_attr(AppAxAttr::ManualAccessibility, true, false);
    assert!(registry.is_active());
    assert!(
        !registry.screen_reader_active(),
        "AXManualAccessibility alone must not count as a screen reader"
    );
    registry.set_attr(AppAxAttr::EnhancedUserInterface, true, false);
    assert!(registry.is_active());
    assert!(
        !registry.screen_reader_active(),
        "AXEnhancedUserInterface must not count as a screen reader without VoiceOver"
    );
    registry.set_attr(AppAxAttr::ManualAccessibility, false, false);
    assert!(registry.is_active());
    assert!(!registry.screen_reader_active());

    // Switch Control alone (workspace_at_active = true, voiceover_active = false) holds the tree
    // active via HeldByWorkspaceAt without marking screen_reader_active.
    registry.set_attr(AppAxAttr::EnhancedUserInterface, false, true);
    assert!(registry.is_active());
    assert!(!registry.screen_reader_active());
    registry.workspace_changed(true, false);
    assert!(registry.is_active());
    assert!(
        !registry.screen_reader_active(),
        "Switch Control alone must not count as a screen reader"
    );

    // VoiceOver toggles screen_reader_active while workspace_at_active keeps the tree held.
    registry.workspace_changed(true, true);
    assert!(registry.is_active());
    assert!(registry.screen_reader_active());
    registry.workspace_changed(true, false);
    assert!(registry.is_active(), "Switch Control keeps HeldByWorkspaceAt active");
    assert!(!registry.screen_reader_active());

    registry.workspace_changed(false, false);
    assert!(!registry.is_active());
    assert!(!registry.screen_reader_active());
}

#[test]
fn voiceover_toggle_wakes_all_windows_across_lazy_active_and_held_modes() {
    let registry = Arc::new(AppAxRegistry::new());
    let wakes = Arc::new(AtomicUsize::new(0));
    let pinned_wakes = Arc::new(AtomicUsize::new(0));
    let mut link = AccessibilityLink::with_wake({
        let w = Arc::clone(&wakes);
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); })
    });
    let mut pinned = AccessibilityLink::with_wake({
        let w = Arc::clone(&pinned_wakes);
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); })
    });
    let (_reg, _direct) = registry.register(&link.shared);
    let (_reg_p, direct_p) = registry.register(&pinned.shared);
    registry.note_direct_view_activation(&direct_p);
    let mut rt = make_rt();
    let mut rt_pinned = make_rt();
    pinned.activate();
    assert!(pinned.service(&mut rt_pinned, "Pinned").is_some());
    pinned_wakes.store(0, Ordering::Relaxed);

    // While Lazy, Switch Control alone does not wake windows or enable screen_reader_active.
    registry.workspace_changed(true, false);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (0, 0));
    assert!(!registry.screen_reader_active());

    // While Lazy, VoiceOver false -> true -> false wakes all registered windows without activating.
    registry.workspace_changed(true, true);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (1, 1));
    assert!(registry.screen_reader_active());
    assert!(!link.receive_core(rt.core_mut(), "Win"));
    assert!(!rt.core().a11y_active());

    // Redundant VoiceOver = true emits zero extra wakes.
    registry.workspace_changed(true, true);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (1, 1));

    registry.workspace_changed(false, false);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (2, 2));
    assert!(!registry.screen_reader_active());

    // AXManualAccessibility activates unpinned window only; adding AXEnhancedUserInterface does
    // not change screen_reader_active or emit an extra wake.
    registry.set_attr(AppAxAttr::ManualAccessibility, true, false);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (3, 2));
    assert!(link.service(&mut rt, "Win").is_some());
    let rev_before = link.published_revision();
    registry.set_attr(AppAxAttr::EnhancedUserInterface, true, false);
    registry.set_attr(AppAxAttr::ManualAccessibility, false, false);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (3, 2));
    assert!(!registry.screen_reader_active());

    // While Active { enhanced: true } remains latched, VoiceOver false -> true -> false wakes all.
    registry.workspace_changed(true, true);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (4, 3));
    assert!(registry.screen_reader_active());
    assert!(!link.receive_core(rt.core_mut(), "Win"));
    assert!(rt.core().a11y_active());
    assert_eq!(link.published_revision(), rev_before);

    registry.workspace_changed(false, false);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (5, 4));
    assert!(!registry.screen_reader_active());
    assert!(registry.is_active(), "latched AXEnhancedUserInterface keeps tree active");

    // In HeldByWorkspaceAt, clearing both workspace AT and VoiceOver deactivates unpinned windows
    // and still wakes pinned windows so they turn off system_screen_reader cleanly.
    registry.workspace_changed(true, true);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (6, 5));
    registry.set_attr(AppAxAttr::EnhancedUserInterface, false, true);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (6, 5));
    assert!(registry.is_active());
    registry.workspace_changed(false, false);
    assert_eq!((wakes.load(Ordering::Relaxed), pinned_wakes.load(Ordering::Relaxed)), (7, 6));
    assert!(!registry.is_active());
    assert!(!registry.screen_reader_active());
    assert!(!link.receive_core(rt.core_mut(), "Win"));
    assert!(!rt.core().a11y_active());
    assert!(!pinned.receive_core(rt_pinned.core_mut(), "Pinned"));
    assert!(rt_pinned.core().a11y_active(), "direct-view-pinned window stays active");
}

#[test]
fn direct_view_lease_state_machine_arms_renews_defers_and_disarms() {
    let t0 = crate::time::now();
    let mut lease = DirectViewLease::default();
    assert_eq!(lease, DirectViewLease::Inactive);
    assert_eq!(lease.deadline(), None);
    assert!(step_direct_view_lease(&mut lease, DirectViewEvent::Turn { now: t0 }).is_empty());

    // Direct NSView activation arms a one-shot 30 s wake deadline.
    assert!(step_direct_view_lease(&mut lease, DirectViewEvent::Activated { now: t0 }).is_empty());
    assert_eq!(
        lease,
        DirectViewLease::Leased {
            due: t0 + IDLE_DEACTIVATE_DURATION
        }
    );
    assert_eq!(lease.deadline(), Some(t0 + IDLE_DEACTIVATE_DURATION));

    // Before due: no check effect.
    let t_early = t0 + Duration::from_secs(29);
    assert!(step_direct_view_lease(&mut lease, DirectViewEvent::Turn { now: t_early }).is_empty());

    // At due: emits CheckLease.
    let t_due = t0 + IDLE_DEACTIVATE_DURATION;
    let fx: Vec<_> = step_direct_view_lease(&mut lease, DirectViewEvent::Turn { now: t_due })
        .into_iter()
        .collect();
    assert_eq!(fx, [DirectViewEffect::CheckLease]);

    // Recent query 12 s ago renews the deadline by the remaining 18 s.
    assert!(
        step_direct_view_lease(
            &mut lease,
            DirectViewEvent::Renewed {
                now: t_due,
                elapsed: Duration::from_secs(12)
            },
        )
        .is_empty()
    );
    assert_eq!(lease.deadline(), Some(t_due + Duration::from_secs(18)));

    // Workspace AT active disarms the background timer (zero idle wakes) until options change or
    // lazy active-turn re-check.
    let t_defer = t_due + Duration::from_secs(18);
    assert!(
        step_direct_view_lease(
            &mut lease,
            DirectViewEvent::DeferredByWorkspaceAt { now: t_defer }
        )
        .is_empty()
    );
    assert_eq!(
        lease,
        DirectViewLease::HeldByWorkspaceAt {
            next_check: t_defer + IDLE_DEACTIVATE_DURATION
        }
    );
    assert_eq!(lease.deadline(), None);
    assert!(
        step_direct_view_lease(
            &mut lease,
            DirectViewEvent::Turn {
                now: t_defer + Duration::from_secs(10)
            },
        )
        .is_empty()
    );

    // Workspace options notification wakes an immediate re-check on the next turn.
    let t_opt = t_defer + Duration::from_secs(11);
    assert!(
        step_direct_view_lease(
            &mut lease,
            DirectViewEvent::WorkspaceOptionsChanged { now: t_opt }
        )
        .is_empty()
    );
    assert_eq!(lease.deadline(), Some(t_opt));
    let fx: Vec<_> = step_direct_view_lease(&mut lease, DirectViewEvent::Turn { now: t_opt })
        .into_iter()
        .collect();
    assert_eq!(fx, [DirectViewEffect::CheckLease]);

    // Disarming returns to Inactive with no timer deadline.
    assert!(step_direct_view_lease(&mut lease, DirectViewEvent::Disarmed).is_empty());
    assert_eq!(lease, DirectViewLease::Inactive);
    assert_eq!(lease.deadline(), None);
}

#[test]
fn lazy_direct_view_lease_stays_active_while_queried_deactivates_after_30s_and_reactivates() {
    let registry = Arc::new(AppAxRegistry::new());
    let wakes = Arc::new(AtomicUsize::new(0));
    let mut link = AccessibilityLink::with_wake({
        let w = Arc::clone(&wakes);
        Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        })
    });
    let (reg, direct_pin) = registry.register(&link.shared);
    let mut rt = make_rt();
    let t0 = crate::time::now();
    let mut lease = DirectViewLease::Inactive;

    // Simulate a one-shot macOS utility querying NSView while AppAxMode::Lazy.
    registry.note_direct_view_activation(&direct_pin);
    assert!(direct_pin.load(Ordering::Acquire));
    link.activate();
    let initial = link.service(&mut rt, "Win").expect("initial full tree");
    assert!(initial.tree.is_some());
    assert!(rt.core().a11y_active());

    let _ = step_direct_view_lease(&mut lease, DirectViewEvent::Activated { now: t0 });
    assert_eq!(lease.deadline(), Some(t0 + IDLE_DEACTIVATE_DURATION));

    // Before 30 s: NotDue, tree stays active.
    assert_eq!(
        poll_direct_view_lease(
            &mut lease,
            &reg,
            &direct_pin,
            &link.shared,
            t0 + Duration::from_secs(15),
            || Some(Duration::from_secs(15)),
            || false,
        ),
        LeaseTickOutcome::NotDue
    );
    assert!(rt.core().a11y_active());

    // At 30 s, if an AT queried 10 s ago: lease renews by 20 s and tree stays active.
    let t30 = t0 + IDLE_DEACTIVATE_DURATION;
    assert_eq!(
        poll_direct_view_lease(
            &mut lease,
            &reg,
            &direct_pin,
            &link.shared,
            t30,
            || Some(Duration::from_secs(10)),
            || false,
        ),
        LeaseTickOutcome::KeptActive
    );
    assert_eq!(lease.deadline(), Some(t30 + Duration::from_secs(20)));
    assert!(direct_pin.load(Ordering::Acquire));
    assert!(link.service(&mut rt, "Win").is_none());
    assert!(rt.core().a11y_active());

    // At 50 s with >= 30 s idle, Lazy mode, and !workspace_at_active(): deactivates cleanly.
    let wakes_before = wakes.load(Ordering::SeqCst);
    let t50 = t30 + Duration::from_secs(20);
    assert_eq!(
        poll_direct_view_lease(
            &mut lease,
            &reg,
            &direct_pin,
            &link.shared,
            t50,
            || Some(IDLE_DEACTIVATE_DURATION),
            || false,
        ),
        LeaseTickOutcome::Deactivated
    );
    assert_eq!(lease, DirectViewLease::Inactive);
    assert_eq!(lease.deadline(), None);
    assert!(!direct_pin.load(Ordering::Acquire));
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before + 1);
    assert!(link.service(&mut rt, "Win").is_none());
    assert!(
        !rt.core().a11y_active(),
        "idle direct-view lease must deactivate runtime tree"
    );

    // Any subsequent direct NSView query transparently re-activates with a full tree.
    registry.note_direct_view_activation(&direct_pin);
    assert!(direct_pin.load(Ordering::Acquire));
    link.activate();
    let reactivated = link.service(&mut rt, "Win").expect("reactivated full tree");
    assert!(reactivated.tree.is_some());
    assert!(
        reactivated
            .nodes
            .iter()
            .any(|(_, n)| n.author_id() == Some("ok"))
    );
    assert!(rt.core().a11y_active());
}

#[test]
fn direct_view_lease_never_deactivates_when_app_ax_pinned_or_workspace_at_active() {
    let t0 = crate::time::now();
    let t30 = t0 + IDLE_DEACTIVATE_DURATION;

    // 1. Pinned by AXManualAccessibility or AXEnhancedUserInterface -> never deactivates.
    for attr in [
        AppAxAttr::ManualAccessibility,
        AppAxAttr::EnhancedUserInterface,
    ] {
        let registry = Arc::new(AppAxRegistry::new());
        let mut link = AccessibilityLink::new();
        let (reg, direct_pin) = registry.register(&link.shared);
        let mut rt = make_rt();
        let mut lease = DirectViewLease::Inactive;

        registry.note_direct_view_activation(&direct_pin);
        link.activate();
        assert!(link.service(&mut rt, "Pinned").is_some());
        let _ = step_direct_view_lease(&mut lease, DirectViewEvent::Activated { now: t0 });

        // Client pins app-level AX before the 30 s direct-view lease expires.
        registry.set_attr(attr, true, false);
        assert!(registry.is_active());

        assert_eq!(
            poll_direct_view_lease(
                &mut lease,
                &reg,
                &direct_pin,
                &link.shared,
                t30,
                || Some(IDLE_DEACTIVATE_DURATION),
                || false,
            ),
            LeaseTickOutcome::KeptActive,
            "lease must never deactivate while {attr:?} is enabled"
        );
        assert_eq!(lease, DirectViewLease::Inactive);
        assert_eq!(lease.deadline(), None);
        assert!(
            !direct_pin.load(Ordering::Acquire),
            "stale direct pin hands off to AppAxMode"
        );
        assert!(link.service(&mut rt, "Pinned").is_none());
        assert!(
            rt.core().a11y_active(),
            "tree must remain active under {attr:?}"
        );

        // Clearing the app-level attribute now cleanly deactivates the handed-off window.
        registry.set_attr(attr, false, false);
        assert!(link.service(&mut rt, "Pinned").is_none());
        assert!(
            !rt.core().a11y_active(),
            "clearing {attr:?} must deactivate handed-off window"
        );
    }

    // 2. Active NSWorkspace AT (VoiceOver / Switch Control) while AppAxMode::Lazy -> defers
    //    immediately even when an AX query just arrived (5 s ago), disarming background wakes
    //    until workspace options change.
    let registry = Arc::new(AppAxRegistry::new());
    let mut link = AccessibilityLink::new();
    let (reg, direct_pin) = registry.register(&link.shared);
    let mut rt = make_rt();
    let mut lease = DirectViewLease::Inactive;

    registry.note_direct_view_activation(&direct_pin);
    link.activate();
    assert!(link.service(&mut rt, "VO").is_some());
    let _ = step_direct_view_lease(&mut lease, DirectViewEvent::Activated { now: t0 });

    assert_eq!(
        poll_direct_view_lease(
            &mut lease,
            &reg,
            &direct_pin,
            &link.shared,
            t30,
            || Some(Duration::from_secs(5)),
            || true,
        ),
        LeaseTickOutcome::KeptActive
    );
    assert_eq!(
        lease,
        DirectViewLease::HeldByWorkspaceAt {
            next_check: t30 + IDLE_DEACTIVATE_DURATION,
        }
    );
    assert_eq!(
        lease.deadline(),
        None,
        "workspace AT deferral must arm zero idle wakes even with recent AX queries"
    );
    assert!(direct_pin.load(Ordering::Acquire));
    assert!(link.service(&mut rt, "VO").is_none());
    assert!(
        rt.core().a11y_active(),
        "workspace AT must prevent direct-view deactivation"
    );

    // Once workspace AT turns off and notifies display options changed, lease deactivates cleanly.
    let t_off = t30 + Duration::from_secs(5);
    let _ = step_direct_view_lease(
        &mut lease,
        DirectViewEvent::WorkspaceOptionsChanged { now: t_off },
    );
    assert_eq!(
        poll_direct_view_lease(
            &mut lease,
            &reg,
            &direct_pin,
            &link.shared,
            t_off,
            || Some(IDLE_DEACTIVATE_DURATION),
            || false,
        ),
        LeaseTickOutcome::Deactivated
    );
    assert!(link.service(&mut rt, "VO").is_none());
    assert!(!rt.core().a11y_active());
}

#[test]
fn direct_view_expiry_followed_by_app_ax_activation_upgrades_to_reactivate() {
    let registry = Arc::new(AppAxRegistry::new());
    let mut link = AccessibilityLink::new();
    let (reg, direct_pin) = registry.register(&link.shared);
    let mut rt = make_rt();
    let mut lease = DirectViewLease::Inactive;
    let t0 = crate::time::now();

    registry.note_direct_view_activation(&direct_pin);
    link.activate();
    assert!(link.service(&mut rt, "Race").is_some());
    let _ = step_direct_view_lease(&mut lease, DirectViewEvent::Activated { now: t0 });

    // Lease expires and atomically clears `direct_view_active` + enqueues `Inbox::deactivate`
    // under the registry lock before `set_attr(ManualAccessibility, true)` runs.
    assert_eq!(
        poll_direct_view_lease(
            &mut lease,
            &reg,
            &direct_pin,
            &link.shared,
            t0 + IDLE_DEACTIVATE_DURATION,
            || Some(IDLE_DEACTIVATE_DURATION),
            || false,
        ),
        LeaseTickOutcome::Deactivated
    );
    registry.set_attr(AppAxAttr::ManualAccessibility, true, false);

    // The queued `Deactivate` was upgraded to `Reactivate`, so the next service emits a full tree.
    let update = link
        .service(&mut rt, "Race")
        .expect("activation after atomic expiry must rebuild full tree");
    assert!(update.tree.is_some());
    assert!(rt.core().a11y_active());
}

#[test]
fn rune_a11y_macos_tracks_per_adapter_ax_queries() {
    const CONTEXT_RS: &str = include_str!("../../../../rune-a11y/src/macos/context.rs");
    const ADAPTER_RS: &str = include_str!("../../../../rune-a11y/src/macos/adapter.rs");
    const NODE_RS: &str = include_str!("../../../../rune-a11y/src/macos/node.rs");
    const NODE_ACTIONS_RS: &str = include_str!("../../../../rune-a11y/src/macos/node/actions.rs");

    for (file, src, snippets) in [
        (
            "context.rs",
            CONTEXT_RS,
            &[
                "pub(crate) last_ax_query_ms: Arc<AtomicU64>,",
                "pub(crate) fn with_ax_query_tracker(",
            ][..],
        ),
        (
            "adapter.rs",
            ADAPTER_RS,
            &[
                "last_ax_query_ms: Arc<AtomicU64>,",
                "pub fn is_active(&self) -> bool",
                "pub(crate) fn note_ax_query(slot: &AtomicU64)",
                "pub fn raise_events(events: QueuedEvents)",
                "pub fn last_ax_query_elapsed(&self) -> Option<Duration>",
                "if in_internal_notification() && !self.is_active()",
                "IN_INTERNAL_NOTIFICATION",
            ][..],
        ),
        (
            "node.rs",
            NODE_RS,
            &["super::adapter::note_ax_query(&context.last_ax_query_ms);"][..],
        ),
        (
            "node/actions.rs",
            NODE_ACTIONS_RS,
            &["super::super::adapter::note_ax_query(&context.last_ax_query_ms);"][..],
        ),
    ] {
        for snippet in snippets {
            assert!(
                src.contains(snippet),
                "crates/rune-a11y/src/macos/{file} must include {snippet}"
            );
        }
    }
}
