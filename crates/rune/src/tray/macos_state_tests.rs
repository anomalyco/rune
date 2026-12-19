use super::{
    LeafPatch, LiveMenuTarget, MacMenuPhase, MenuSyncPlan, collect_open_leaves, diff_open_leaves,
    plan_menu_sync,
};
use crate::tray::{MAX_SUBMENU_DEPTH, TrayItem};
use crate::{KeyPlatform, Shortcut};

fn mac_shortcut(accel: &str) -> Shortcut {
    Shortcut::parse_on(accel, KeyPlatform::Mac).unwrap()
}

#[test]
fn mac_menu_phase_tracks_popup_lifecycle_and_blocks_reentrancy() {
    let mut phase = MacMenuPhase::default();
    assert_eq!(phase, MacMenuPhase::Idle);
    assert!(!phase.blocks_click());
    assert!(!phase.is_tracking());
    assert_eq!(phase.live_menu_target(), LiveMenuTarget::None);
    assert!(!phase.defer_attached_detach());

    // PreparingPopup blocks re-entrant clicks/refills but does not target an open menu yet.
    assert!(phase.begin_prepare_popup());
    assert_eq!(phase, MacMenuPhase::PreparingPopup);
    assert!(phase.blocks_click());
    assert!(phase.blocks_refill());
    assert!(!phase.begin_prepare_popup());
    assert!(!phase.begin_refill_attached());
    assert!(!phase.is_tracking());
    assert_eq!(phase.live_menu_target(), LiveMenuTarget::None);
    assert!(!phase.defer_attached_detach());

    // TrackingPopup directs live set_menu patches to Popup and defers attached detaches.
    phase.begin_tracking_popup();
    assert_eq!(phase, MacMenuPhase::TrackingPopup);
    assert!(phase.blocks_click());
    assert!(phase.is_tracking());
    assert_eq!(phase.live_menu_target(), LiveMenuTarget::Popup);
    assert!(phase.defer_attached_detach());

    // Ending popup returns cleanly to Idle.
    phase.end_popup();
    assert_eq!(phase, MacMenuPhase::Idle);
    assert!(!phase.is_tracking());
    assert_eq!(phase.live_menu_target(), LiveMenuTarget::None);
}

#[test]
fn mac_menu_phase_tracks_attached_menu_normal_and_reverse_delegate_order() {
    let mut phase = MacMenuPhase::Idle;

    // Normal AppKit order: menuNeedsUpdate: -> menuWillOpen: -> menuDidClose:.
    assert!(phase.begin_refill_attached());
    assert_eq!(phase, MacMenuPhase::RefillingAttached { was_tracking: false });
    assert!(phase.blocks_click());
    assert!(!phase.defer_attached_detach(), "emptying menu during MenuOpened still detaches immediately");
    assert_eq!(phase.live_menu_target(), LiveMenuTarget::None);
    phase.end_refill_attached(true);
    assert_eq!(phase, MacMenuPhase::Idle);

    phase.attached_will_open();
    assert_eq!(phase, MacMenuPhase::TrackingAttached);
    assert!(phase.blocks_click());
    assert!(!phase.begin_prepare_popup());
    assert_eq!(phase, MacMenuPhase::TrackingAttached);
    assert!(phase.is_tracking());
    assert_eq!(phase.live_menu_target(), LiveMenuTarget::Attached);
    assert!(phase.defer_attached_detach());

    // If AppKit invokes menuNeedsUpdate: while already tracking, TrackingAttached is preserved
    // unless the menu was detached.
    assert!(phase.begin_refill_attached());
    assert_eq!(phase, MacMenuPhase::RefillingAttached { was_tracking: true });
    assert!(phase.defer_attached_detach());
    phase.end_refill_attached(true);
    assert_eq!(phase, MacMenuPhase::TrackingAttached);

    assert!(phase.attached_did_close());
    assert_eq!(phase, MacMenuPhase::Idle);
    assert!(!phase.attached_did_close());

    // Reset clears tracking state on tray drop.
    phase.attached_will_open();
    assert!(phase.is_tracking());
    phase.reset();
    assert_eq!(phase, MacMenuPhase::Idle);
}

#[test]
fn plan_menu_sync_coalesces_background_updates_and_skips_closed_default_tray() {
    let mut queued = false;
    // Default closed tray (menu_on_primary_click=false, menu_open=false) needs no main-thread hop.
    assert_eq!(plan_menu_sync(false, false, false, &mut queued), MenuSyncPlan::None);
    assert_eq!(plan_menu_sync(false, false, true, &mut queued), MenuSyncPlan::None);
    assert!(!queued);

    // Pop-up menu open on default tray posts a main-queue sync off-main and coalesces repeats.
    assert_eq!(plan_menu_sync(false, true, false, &mut queued), MenuSyncPlan::PostToMain);
    assert!(queued);
    assert_eq!(plan_menu_sync(false, true, false, &mut queued), MenuSyncPlan::None);
    // Main-thread calls run immediately even if a background sync was already queued.
    assert_eq!(plan_menu_sync(false, true, true, &mut queued), MenuSyncPlan::RunNow);

    // Clearing `queued` (as `apply_menu` does on the main thread) allows the next bg update to post.
    queued = false;
    assert_eq!(plan_menu_sync(true, true, false, &mut queued), MenuSyncPlan::PostToMain);
    assert!(queued);
    assert_eq!(plan_menu_sync(true, true, false, &mut queued), MenuSyncPlan::None);
}

#[test]
fn diff_open_leaves_updates_title_checked_enabled_and_shortcut_in_place() {
    let initial = vec![
        TrayItem::action("progress", "Progress 0%"),
        TrayItem::Separator,
        TrayItem::check("sync", "Syncing…", false).enabled(false),
        TrayItem::action("pause", "Pause").key_equivalent(mac_shortcut("mod+p")),
        TrayItem::action("quit", "Quit"),
    ];
    let mut open = collect_open_leaves(&initial);
    assert_eq!(open.len(), 4);

    // Updating progress title, check state, enabled flag, and shortcut leaves unchanged items alone.
    let next = vec![
        TrayItem::action("progress", "Progress 42%"),
        TrayItem::Separator,
        TrayItem::check("sync", "Synced", true).enabled(true),
        TrayItem::action("pause", "Resume").key_equivalent(mac_shortcut("mod+r")),
        TrayItem::action("quit", "Quit"),
    ];
    let patches = diff_open_leaves(&mut open, &next);
    assert_eq!(
        patches,
        vec![
            LeafPatch {
                index: 0,
                label: Some("Progress 42%".into()),
                enabled: None,
                checked: None,
                shortcut: None,
            },
            LeafPatch {
                index: 1,
                label: Some("Synced".into()),
                enabled: Some(true),
                checked: Some(true),
                shortcut: None,
            },
            LeafPatch {
                index: 2,
                label: Some("Resume".into()),
                enabled: None,
                checked: None,
                shortcut: Some(Some(mac_shortcut("mod+r"))),
            },
        ]
    );
    assert_eq!(open[0].label, "Progress 42%");
    assert!(open[1].enabled);
    assert!(open[1].checked);
    assert_eq!(open[2].shortcut, Some(mac_shortcut("mod+r")));

    // Repeating with identical items produces zero patches.
    assert!(diff_open_leaves(&mut open, &next).is_empty());

    // Switching Check -> Action clears checked state, and clearing a shortcut emits Some(None).
    let cleared = vec![
        TrayItem::action("progress", "Progress 42%"),
        TrayItem::action("sync", "Synced"),
        TrayItem::action("pause", "Resume"),
        TrayItem::action("quit", "Quit"),
    ];
    let patches = diff_open_leaves(&mut open, &cleared);
    assert_eq!(
        patches,
        vec![
            LeafPatch {
                index: 1,
                label: None,
                enabled: None,
                checked: Some(false),
                shortcut: None,
            },
            LeafPatch {
                index: 2,
                label: None,
                enabled: None,
                checked: None,
                shortcut: Some(None),
            },
        ]
    );
}

#[test]
fn diff_open_leaves_handles_submenus_ancestor_enabled_duplicates_and_add_remove() {
    let initial = vec![
        TrayItem::action("dup", "First 0"),
        TrayItem::action("dup", "Second 0"),
        TrayItem::action("removed", "Will Go"),
        TrayItem::submenu(
            "Jobs",
            vec![
                TrayItem::action("job1", "Build 10%"),
                TrayItem::check("job2", "Watch", true),
            ],
        ),
    ];
    let mut open = collect_open_leaves(&initial);
    assert_eq!(open.len(), 5);

    // Reordered, with an added item, a removed item, duplicate ids, and a disabled submenu.
    let next = vec![
        TrayItem::action("added", "New Item"),
        TrayItem::action("dup", "First 1"),
        TrayItem::submenu(
            "Jobs",
            vec![
                TrayItem::check("job2", "Watch", false),
                TrayItem::action("job1", "Build 90%"),
            ],
        )
        .enabled(false),
        TrayItem::action("dup", "Second 1"),
    ];
    let patches = diff_open_leaves(&mut open, &next);
    assert_eq!(
        patches,
        vec![
            LeafPatch {
                index: 0,
                label: Some("First 1".into()),
                enabled: None,
                checked: None,
                shortcut: None,
            },
            LeafPatch {
                index: 1,
                label: Some("Second 1".into()),
                enabled: None,
                checked: None,
                shortcut: None,
            },
            LeafPatch {
                index: 3,
                label: Some("Build 90%".into()),
                enabled: Some(false),
                checked: None,
                shortcut: None,
            },
            LeafPatch {
                index: 4,
                label: None,
                enabled: Some(false),
                checked: Some(false),
                shortcut: None,
            },
        ]
    );
    // Removed item stays untouched while open; submenu descendants reflect disabled parent.
    assert_eq!(open[2].label, "Will Go");
    assert!(!open[3].enabled);
    assert!(!open[4].enabled);

    // Empty menu produces no patches while open.
    assert!(diff_open_leaves(&mut open, &[]).is_empty());
}

#[test]
fn collect_and_diff_respect_max_submenu_depth() {
    let mut deep = TrayItem::action("too-deep", "Old");
    for level in 0..(MAX_SUBMENU_DEPTH + 1) {
        deep = TrayItem::submenu(format!("L{level}"), vec![deep]);
    }
    assert!(collect_open_leaves(&[deep]).is_empty());

    let mut at_limit = TrayItem::action("at-limit", "Old");
    for level in 0..MAX_SUBMENU_DEPTH {
        at_limit = TrayItem::submenu(format!("L{level}"), vec![at_limit]);
    }
    let mut open = collect_open_leaves(&[at_limit]);
    assert_eq!(open.len(), 1);
    let mut updated = TrayItem::action("at-limit", "New");
    for level in 0..MAX_SUBMENU_DEPTH {
        updated = TrayItem::submenu(format!("L{level}"), vec![updated]);
    }
    let patches = diff_open_leaves(&mut open, &[updated]);
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0].label.as_deref(), Some("New"));
}
