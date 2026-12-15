use super::*;
use std::path::Path;

#[test]
fn detects_standard_and_case_insensitive_app_bundles() {
    assert_eq!(
        bundle_of(Path::new("/Applications/MyApp.app/Contents/MacOS/my-app")),
        Some(PathBuf::from("/Applications/MyApp.app")),
    );
    assert_eq!(
        bundle_of(Path::new("/Applications/MyApp.App/Contents/MacOS/my-app")),
        Some(PathBuf::from("/Applications/MyApp.App")),
    );
    assert_eq!(
        bundle_of(Path::new("/Applications/MyApp.APP/Contents/MacOS/my-app")),
        Some(PathBuf::from("/Applications/MyApp.APP")),
    );
}

#[test]
fn rejects_bare_executables_and_malformed_bundle_paths() {
    for path in [
        "target/debug/my-app",
        "/tmp/project/target/debug/my-app",
        "/tmp/project/target/release/my-app",
        "/usr/local/bin/my-app",
        "/.app/Contents/MacOS/my-app",
        "/Applications/MyApp.app/Contents/MacOS",
        "/Applications/MyApp.app/Contents/MacOS/nested/my-app",
        "/Applications/MyApp.app/Contents/Resources/my-app",
        "/Applications/MyApp.app/MacOS/my-app",
        "/Applications/MyApp.bundle/Contents/MacOS/my-app",
    ] {
        assert_eq!(bundle_of(Path::new(path)), None, "expected bare/non-bundle for {path}");
    }
}

#[test]
fn detects_non_ascii_and_symlinked_bundle_paths() {
    assert_eq!(
        bundle_of(Path::new("/Applications/日本語アプリ.app/Contents/MacOS/アプリ")),
        Some(PathBuf::from("/Applications/日本語アプリ.app")),
    );
    assert_eq!(
        bundle_of(Path::new("/opt/café.app/Contents/MacOS/café-bin")),
        Some(PathBuf::from("/opt/café.app")),
    );
    // An executable symlink inside `Contents/MacOS/` stays bundled; a symlink in `bin/` is bare.
    assert_eq!(
        bundle_of(Path::new("/tmp/Stage.app/Contents/MacOS/my-app-symlink")),
        Some(PathBuf::from("/tmp/Stage.app")),
    );
    assert_eq!(bundle_of(Path::new("/tmp/bin/my-app-symlink")), None);

    // Real filesystem check (including an actual Unix symlink inside `Contents/MacOS/`):
    // `bundle_of` inspects the given path without dereferencing away the `.app` wrapper.
    let base = std::env::temp_dir().join(format!("rune-launch-policy-test-{}", std::process::id()));
    let bundle = base.join("Demo.app");
    let macos = bundle.join("Contents").join("MacOS");
    let bare = base.join("target").join("debug").join("demo");
    std::fs::remove_dir_all(&base).ok();
    std::fs::create_dir_all(&macos).unwrap();
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    std::fs::write(&bare, b"").unwrap();
    let bundled_exe = macos.join("demo");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&bare, &bundled_exe).unwrap();
    #[cfg(not(unix))]
    std::fs::write(&bundled_exe, b"").unwrap();

    assert_eq!(bundle_of(&bundled_exe), Some(bundle));
    assert_eq!(bundle_of(&bare), None);
    std::fs::remove_dir_all(&base).ok();
}

#[test]
fn defaults_to_plain_launch_for_both_bundles_and_bare_executables() {
    // Plain main-thread launch is the default even for bundled `.app` apps.
    assert!(!should_parallel_launch(true, false, false));
    assert!(!should_parallel_launch(false, false, false));

    // `RUNE_LAUNCH_PARALLEL` opts bundled `.app` launches back in, never bare executables.
    assert!(should_parallel_launch(true, false, true));
    assert!(!should_parallel_launch(false, false, true));

    // `RUNE_LAUNCH_PLAIN` always wins over `RUNE_LAUNCH_PARALLEL`.
    assert!(!should_parallel_launch(true, true, false));
    assert!(!should_parallel_launch(true, true, true));
    assert!(!should_parallel_launch(false, true, false));
    assert!(!should_parallel_launch(false, true, true));

    // Windowless or accessory launches suppress parallel warm-up threads even with `RUNE_LAUNCH_PARALLEL`.
    assert!(should_parallel_launch_for(true, false, true, true));
    assert!(!should_parallel_launch_for(true, false, true, false));
    assert!(!should_parallel_launch_for(true, false, false, true));
    assert!(!should_parallel_launch_for(true, true, true, true));
    assert!(!should_parallel_launch_for(false, false, true, true));
}

#[test]
fn promotes_foreground_for_activating_launches_even_when_unbundled_or_plain() {
    // Plain launch keeps off-thread warm-up disabled by default, while activating non-accessory
    // launches (both bundled .app and unbundled binaries) promote main-thread foreground QoS.
    assert!(!should_parallel_launch(true, false, false));
    assert!(!should_parallel_launch_for(true, false, false, true));
    assert!(should_promote_foreground(true, true));
    assert!(should_promote_foreground(false, true));

    // Inactive and accessory launches never promote foreground scheduling.
    assert!(!should_promote_foreground(true, false));
    assert!(!should_promote_foreground(false, false));
}

#[test]
fn early_init_defaults_on_for_unbundled_and_stays_post_launch_for_bundled() {
    // Unbundled binaries initialize in `applicationWillFinishLaunching:` by default so Frame 0
    // overlaps `-[NSApplication finishLaunching]`, while accessory and `RUNE_WINDOW_AFTER_LAUNCH`
    // stay on post-launch order.
    assert!(should_init_before_finish_launching_for(false, false, false, false));
    assert!(should_init_before_finish_launching_for(false, false, false, true));
    assert!(!should_init_before_finish_launching_for(false, true, false, false));
    assert!(!should_init_before_finish_launching_for(false, true, false, true));
    assert!(!should_init_before_finish_launching_for(false, false, true, false));
    assert!(!should_init_before_finish_launching_for(false, false, true, true));
    assert!(!should_init_before_finish_launching_for(false, true, true, false));
    assert!(!should_init_before_finish_launching_for(false, true, true, true));

    // Bundled `.app` apps keep macOS 27 post-launch ordering by default; `RUNE_WINDOW_BEFORE_LAUNCH`
    // opts non-accessory bundled apps into early init unless `RUNE_WINDOW_AFTER_LAUNCH` is also set.
    assert!(!should_init_before_finish_launching_for(true, false, false, false));
    assert!(should_init_before_finish_launching_for(true, false, false, true));
    assert!(!should_init_before_finish_launching_for(true, true, false, false));
    assert!(!should_init_before_finish_launching_for(true, true, false, true));
    assert!(!should_init_before_finish_launching_for(true, false, true, false));
    assert!(!should_init_before_finish_launching_for(true, false, true, true));
    assert!(!should_init_before_finish_launching_for(true, true, true, false));
    assert!(!should_init_before_finish_launching_for(true, true, true, true));

    // Wrapper follows the current process's bundle status (unit-test binaries are unbundled).
    let expected_default =
        !std::env::current_exe().ok().is_some_and(|exe| bundle_of(&exe).is_some());
    assert_eq!(should_init_before_finish_launching(false, false, false), expected_default);
    assert!(!should_init_before_finish_launching(true, false, false));
    assert!(should_init_before_finish_launching(false, false, true));
    assert!(!should_init_before_finish_launching(false, true, true));
}

#[test]
fn launch_activation_matrix_for_open_inactive_accessory_and_env() {
    // Normal launch: takes foreground activation, keeps regular Dock/menu policy.
    let normal = LaunchActivation::resolve(false, false, false);
    assert!(!normal.inactive);
    assert!(!normal.accessory_policy);
    assert!(normal.takes_activation());
    assert!(normal.activate_ignoring_other_apps());

    // App::open_inactive() alone: stays inactive at launch without dropping the Dock icon or menu.
    let open_inactive = LaunchActivation::resolve(false, true, false);
    assert!(open_inactive.inactive);
    assert!(!open_inactive.accessory_policy);
    assert!(!open_inactive.takes_activation());
    assert!(!open_inactive.activate_ignoring_other_apps());

    // RUNE_OPEN_INACTIVE alone: stays inactive at launch while keeping regular activation policy.
    let env_inactive = LaunchActivation::resolve(false, false, true);
    assert!(env_inactive.inactive);
    assert!(!env_inactive.accessory_policy);
    assert!(!env_inactive.takes_activation());
    assert!(!env_inactive.activate_ignoring_other_apps());

    // App::accessory() alone: inactive at launch and switches to ActivationPolicy::Accessory.
    let accessory = LaunchActivation::resolve(true, false, false);
    assert!(accessory.inactive);
    assert!(accessory.accessory_policy);
    assert!(!accessory.takes_activation());
    assert!(!accessory.activate_ignoring_other_apps());

    // All remaining combinations with at least one inactive trigger stay inactive, and
    // accessory_policy tracks accessory exclusively.
    for (acc, opt, env) in [
        (false, true, true),
        (true, true, false),
        (true, false, true),
        (true, true, true),
    ] {
        let resolved = LaunchActivation::resolve(acc, opt, env);
        assert!(resolved.inactive, "expected inactive for ({acc}, {opt}, {env})");
        assert_eq!(resolved.accessory_policy, acc);
        assert!(!resolved.takes_activation());
        assert!(!resolved.activate_ignoring_other_apps());
    }
}

#[test]
fn launch_role_state_defers_demotion_while_active_unfocused_and_demotes_at_idle_rest() {
    let idle = LaunchActivity::default();

    // Active launch keeps foreground role and never demotes.
    let mut state = LaunchRoleState::Unraised;
    assert!(!state.is_pending());
    assert!(step_launch_role(&mut state, LaunchRoleEvent::Promoted).is_empty());
    assert_eq!(state, LaunchRoleState::Raised);
    assert!(state.is_pending());
    let eff: Vec<_> = step_launch_role(&mut state, LaunchRoleEvent::LaunchFinished)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![LaunchRoleEffect::ArmPostLaunchCheck]);
    assert_eq!(state, LaunchRoleState::Checking);
    // Duplicate LaunchFinished does not re-arm the check timer.
    assert!(step_launch_role(&mut state, LaunchRoleEvent::LaunchFinished).is_empty());
    assert!(
        step_launch_role(
            &mut state,
            LaunchRoleEvent::PostLaunchCheck { is_active: true, activity: idle },
        )
        .is_empty()
    );
    assert_eq!(state, LaunchRoleState::KeptForeground);
    assert!(!state.is_pending());

    // Static or windowless inactive launch with no active windows demotes at PostLaunchCheck.
    let mut static_bg = LaunchRoleState::Unraised;
    step_launch_role(&mut static_bg, LaunchRoleEvent::Promoted);
    step_launch_role(&mut static_bg, LaunchRoleEvent::LaunchFinished);
    // Pre-grace IdleRest while Checking waits for PostLaunchCheck so AppKit finishes activation.
    assert!(
        step_launch_role(
            &mut static_bg,
            LaunchRoleEvent::IdleRest { is_active: false, activity: idle },
        )
        .is_empty()
    );
    assert_eq!(static_bg, LaunchRoleState::Checking);
    let eff: Vec<_> = step_launch_role(
        &mut static_bg,
        LaunchRoleEvent::PostLaunchCheck { is_active: false, activity: idle },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![LaunchRoleEffect::Demote]);
    assert_eq!(static_bg, LaunchRoleState::Demoted);
    assert!(!static_bg.is_pending());

    // Active windows and `RUNE_PERF=1` each defer demotion past PostLaunchCheck until IdleRest.
    let active_cases = [
        LaunchActivity { has_active_windows: true, ..idle },
        LaunchActivity { perf_probe: true, ..idle },
    ];
    for active_work in active_cases {
        assert!(active_work.keeps_foreground_qos());
        let mut s = LaunchRoleState::Unraised;
        step_launch_role(&mut s, LaunchRoleEvent::Promoted);
        step_launch_role(&mut s, LaunchRoleEvent::LaunchFinished);
        assert!(
            step_launch_role(
                &mut s,
                LaunchRoleEvent::PostLaunchCheck { is_active: false, activity: active_work },
            )
            .is_empty(),
            "active unfocused work {active_work:?} must defer demotion instead of dropping to E-cores"
        );
        assert_eq!(s, LaunchRoleState::DeferredUntilRest);
        assert!(s.is_pending());

        // IdleRest on one window while another window stays active or RUNE_PERF=1 is set keeps
        // DeferredUntilRest without demoting.
        assert!(
            step_launch_role(
                &mut s,
                LaunchRoleEvent::IdleRest { is_active: false, activity: active_work },
            )
            .is_empty()
        );
        assert_eq!(s, LaunchRoleState::DeferredUntilRest);

        // Once the last active window rests/closes while inactive, demote once.
        let eff: Vec<_> = step_launch_role(
            &mut s,
            LaunchRoleEvent::IdleRest { is_active: false, activity: idle },
        )
        .into_iter()
        .collect();
        assert_eq!(eff, vec![LaunchRoleEffect::Demote]);
        assert_eq!(s, LaunchRoleState::Demoted);
        assert!(!s.is_pending());

        // Subsequent IdleRest events are idempotent no-ops.
        assert!(
            step_launch_role(
                &mut s,
                LaunchRoleEvent::IdleRest { is_active: false, activity: idle },
            )
            .is_empty()
        );
    }

    // Becoming active while DeferredUntilRest hands ownership to AppKit without demoting.
    let mut activated = LaunchRoleState::Unraised;
    step_launch_role(&mut activated, LaunchRoleEvent::Promoted);
    step_launch_role(&mut activated, LaunchRoleEvent::LaunchFinished);
    step_launch_role(
        &mut activated,
        LaunchRoleEvent::PostLaunchCheck {
            is_active: false,
            activity: LaunchActivity { has_active_windows: true, ..idle },
        },
    );
    assert_eq!(activated, LaunchRoleState::DeferredUntilRest);
    assert!(
        step_launch_role(
            &mut activated,
            LaunchRoleEvent::IdleRest { is_active: true, activity: idle },
        )
        .is_empty()
    );
    assert_eq!(activated, LaunchRoleState::KeptForeground);
    assert!(!activated.is_pending());

    // Unraised state ignores LaunchFinished / IdleRest.
    let mut unraised = LaunchRoleState::Unraised;
    assert!(step_launch_role(&mut unraised, LaunchRoleEvent::LaunchFinished).is_empty());
    assert!(
        step_launch_role(
            &mut unraised,
            LaunchRoleEvent::IdleRest { is_active: false, activity: idle },
        )
        .is_empty()
    );
    assert_eq!(unraised, LaunchRoleState::Unraised);
}

#[test]
fn perf_probe_enabled_matches_explicit_one_only() {
    assert!(perf_probe_enabled(Some("1")));
    assert!(perf_probe_enabled(Some(" 1 ")));
    assert!(!perf_probe_enabled(None));
    assert!(!perf_probe_enabled(Some("")));
    assert!(!perf_probe_enabled(Some("0")));
    assert!(!perf_probe_enabled(Some("true")));
}
