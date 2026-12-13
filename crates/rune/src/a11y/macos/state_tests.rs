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
fn app_ax_mode_screen_reader_active_excludes_manual_accessibility_only() {
    assert!(!AppAxMode::Lazy.screen_reader_active());
    assert!(!AppAxMode::Active { manual: true, enhanced: false }.screen_reader_active());
    assert!(AppAxMode::Active { manual: false, enhanced: true }.screen_reader_active());
    assert!(AppAxMode::Active { manual: true, enhanced: true }.screen_reader_active());
    assert!(AppAxMode::HeldByWorkspaceAt.screen_reader_active());

    let registry = AppAxRegistry::new();
    assert!(!registry.screen_reader_active());
    registry.set_attr(AppAxAttr::ManualAccessibility, true, false);
    assert!(registry.is_active());
    assert!(
        !registry.screen_reader_active(),
        "AXManualAccessibility alone must not count as a screen reader"
    );
    registry.set_attr(AppAxAttr::EnhancedUserInterface, true, false);
    assert!(registry.screen_reader_active());
    registry.set_attr(AppAxAttr::EnhancedUserInterface, false, false);
    assert!(
        !registry.screen_reader_active(),
        "dropping AXEnhancedUserInterface while manual remains clears screen reader"
    );
    registry.set_attr(AppAxAttr::ManualAccessibility, false, true);
    assert!(registry.screen_reader_active(), "HeldByWorkspaceAt keeps screen reader active");
    registry.workspace_changed(false);
    assert!(!registry.screen_reader_active());
}

#[test]
fn enhanced_ui_toggle_while_manual_active_wakes_windows_without_reactivating() {
    let registry = Arc::new(AppAxRegistry::new());
    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    let mut link = AccessibilityLink::with_wake(Arc::new(move || {
        wake_count.fetch_add(1, Ordering::Relaxed);
    }));
    let (_reg, _direct) = registry.register(&link.shared);
    let mut rt = make_rt();

    // AXManualAccessibility activates the tree (wakes once), without enabling screen-reader mode.
    registry.set_attr(AppAxAttr::ManualAccessibility, true, false);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(!registry.screen_reader_active());
    let _ = link.service(&mut rt, "Win");
    let rev_before = link.published_revision();
    assert!(rt.core().a11y_active());

    // Turning on AXEnhancedUserInterface while AXManualAccessibility is already active must wake
    // registered windows so covered dirty windows arm their 1 Hz refresh, without deactivating.
    registry.set_attr(AppAxAttr::EnhancedUserInterface, true, false);
    assert_eq!(wakes.load(Ordering::Relaxed), 2, "screen-reader activation must wake windows");
    assert!(registry.screen_reader_active());
    assert!(!link.receive_core(rt.core_mut(), "Win"), "must not spuriously re-activate or deactivate");
    assert!(rt.core().a11y_active());
    assert_eq!(link.published_revision(), rev_before);

    // Turning off AXEnhancedUserInterface while AXManualAccessibility stays active wakes again.
    registry.set_attr(AppAxAttr::EnhancedUserInterface, false, false);
    assert_eq!(wakes.load(Ordering::Relaxed), 3, "screen-reader deactivation must wake windows");
    assert!(!registry.screen_reader_active());
    assert!(!link.receive_core(rt.core_mut(), "Win"));
    assert!(rt.core().a11y_active());

    // Redundant manual set (no mode or screen-reader change) emits zero wakes.
    registry.set_attr(AppAxAttr::ManualAccessibility, true, false);
    assert_eq!(wakes.load(Ordering::Relaxed), 3);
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
fn vendored_accesskit_macos_tracks_per_adapter_ax_queries_and_patch_preserves_it() {
    const CONTEXT_RS: &str = include_str!("../../../../../vendor/accesskit_macos/src/context.rs");
    const ADAPTER_RS: &str = include_str!("../../../../../vendor/accesskit_macos/src/adapter.rs");
    const SUBCLASS_RS: &str = include_str!("../../../../../vendor/accesskit_macos/src/subclass.rs");
    const NODE_RS: &str = include_str!("../../../../../vendor/accesskit_macos/src/node.rs");
    const MACOS_PATCH: &str = include_str!("../../../../../vendor/accesskit_macos.patch");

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
                "pub(crate) fn is_active(&self) -> bool",
                "pub(crate) fn last_ax_query_ms(&self) -> &Arc<AtomicU64>",
            ][..],
        ),
        (
            "subclass.rs",
            SUBCLASS_RS,
            &[
                "pub(crate) fn note_ax_query(slot: &AtomicU64)",
                "pub fn raise_events(events: QueuedEvents)",
                "pub fn last_ax_query_elapsed(&self) -> Option<Duration>",
                "if in_internal_notification() && !state.adapter.is_active()",
                "IN_INTERNAL_NOTIFICATION",
            ][..],
        ),
        (
            "node.rs",
            NODE_RS,
            &["crate::subclass::note_ax_query(&context.last_ax_query_ms);"][..],
        ),
    ] {
        for snippet in snippets {
            assert!(
                src.contains(snippet),
                "vendor/accesskit_macos/src/{file} must include {snippet}"
            );
            assert!(
                MACOS_PATCH.contains(snippet),
                "vendor/accesskit_macos.patch must preserve {snippet}"
            );
        }
    }
}
