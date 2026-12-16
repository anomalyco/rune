use super::*;

#[test]
fn quit_reason_merge_prefers_session_end_over_update_over_user_over_unknown() {
    use QuitReason::*;
    assert!(!User.is_session_end() && !User.is_update());
    assert!(!Update.is_session_end() && Update.is_update());
    assert!(SessionEnd.is_session_end() && !SessionEnd.is_update());
    assert!(!Unknown.is_session_end() && !Unknown.is_update());

    assert_eq!(Unknown.merge(Unknown), Unknown);
    assert_eq!(Unknown.merge(User), User);
    assert_eq!(User.merge(Unknown), User);
    assert_eq!(User.merge(User), User);
    assert_eq!(Unknown.merge(Update), Update);
    assert_eq!(Update.merge(Unknown), Update);
    assert_eq!(User.merge(Update), Update);
    assert_eq!(Update.merge(User), Update);
    assert_eq!(Update.merge(Update), Update);
    assert_eq!(Unknown.merge(SessionEnd), SessionEnd);
    assert_eq!(SessionEnd.merge(Unknown), SessionEnd);
    assert_eq!(User.merge(SessionEnd), SessionEnd);
    assert_eq!(SessionEnd.merge(User), SessionEnd);
    assert_eq!(Update.merge(SessionEnd), SessionEnd);
    assert_eq!(SessionEnd.merge(Update), SessionEnd);
    assert_eq!(SessionEnd.merge(SessionEnd), SessionEnd);
}

#[test]
fn macos_ae_quit_reason_four_char_codes_classify_logout_restart_shutdown() {
    // Missing kAEQuitReason (Cmd+Q, menu Quit, Dock Quit without reason): interactive user quit.
    assert_eq!(mac_ae::classify_quit_reason(None), QuitReason::User);

    // Every Apple loginwindow logout / restart / shutdown kAEQuitReason code -> SessionEnd.
    for (label, code) in [
        ("kAELogOut", mac_ae::LOG_OUT),
        ("kAEReallyLogOut", mac_ae::REALLY_LOG_OUT),
        ("kAEShowRestartDialog", mac_ae::SHOW_RESTART_DIALOG),
        ("kAERestart", mac_ae::RESTART),
        ("kAEShowShutdownDialog", mac_ae::SHOW_SHUTDOWN_DIALOG),
        ("kAEShutDown", mac_ae::SHUT_DOWN),
    ] {
        assert_eq!(
            mac_ae::classify_quit_reason(Some(code)),
            QuitReason::SessionEnd,
            "{label} ({code:#010x}) must classify as SessionEnd",
        );
    }

    // Verify exact four-character code values against Apple's AERegistry.h / AppleEvents.h.
    assert_eq!(mac_ae::CORE_EVENT_CLASS, 0x6165_7674);
    assert_eq!(mac_ae::QUIT_APPLICATION, 0x7175_6974);
    assert_eq!(mac_ae::QUIT_REASON_KEYWORD, 0x7768_793f);
    assert_eq!(mac_ae::LOG_OUT, 0x6c6f_676f);
    assert_eq!(mac_ae::REALLY_LOG_OUT, 0x726c_676f);
    assert_eq!(mac_ae::SHOW_RESTART_DIALOG, 0x7272_7374);
    assert_eq!(mac_ae::RESTART, 0x7265_7374);
    assert_eq!(mac_ae::SHOW_SHUTDOWN_DIALOG, 0x7273_646e);
    assert_eq!(mac_ae::SHUT_DOWN, 0x7368_7574);

    // Unrecognized or uncoercible (0) reason descriptors classify as Unknown.
    assert_eq!(mac_ae::classify_quit_reason(Some(0)), QuitReason::Unknown);
    assert_eq!(mac_ae::classify_quit_reason(Some(u32::from_be_bytes(*b"quia"))), QuitReason::Unknown);
    assert_eq!(mac_ae::classify_quit_reason(Some(u32::from_be_bytes(*b"nope"))), QuitReason::Unknown);
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_apple_event_descriptor_classification_reads_attribute_and_parameter() {
    use rune_objc::{AnyObject, autoreleasepool, class, msg_send};

    // No current Apple Event (e.g. Cmd+Q or Quit menu item) -> User.
    assert_eq!(mac::classify_apple_event(None), QuitReason::User);

    // SAFETY: Foundation constructors only; descriptors are built in memory and never sent.
    autoreleasepool(|| unsafe {
        let make_quit_event = || -> *mut AnyObject {
            msg_send![
                class!(NSAppleEventDescriptor),
                appleEventWithEventClass: mac_ae::CORE_EVENT_CLASS,
                eventID: mac_ae::QUIT_APPLICATION,
                targetDescriptor: std::ptr::null_mut::<AnyObject>(),
                returnID: -1i16,
                transactionID: 0i32
            ]
        };

        // Plain 'aevt'/'quit' without kAEQuitReason (Dock Quit) -> User.
        let plain = make_quit_event();
        assert_eq!(mac::classify_apple_event(plain.as_ref()), QuitReason::User);

        // Non-quit Apple Event (e.g. 'aevt'/'odoc') -> User.
        let other: *mut AnyObject = msg_send![
            class!(NSAppleEventDescriptor),
            appleEventWithEventClass: mac_ae::CORE_EVENT_CLASS,
            eventID: u32::from_be_bytes(*b"odoc"),
            targetDescriptor: std::ptr::null_mut::<AnyObject>(),
            returnID: -1i16,
            transactionID: 0i32
        ];
        assert_eq!(mac::classify_apple_event(other.as_ref()), QuitReason::User);

        // Attribute descriptor carrying kAEQuitReason as typeEnumerated (enumCodeValue).
        for code in [
            mac_ae::LOG_OUT,
            mac_ae::REALLY_LOG_OUT,
            mac_ae::SHOW_RESTART_DIALOG,
            mac_ae::RESTART,
            mac_ae::SHOW_SHUTDOWN_DIALOG,
            mac_ae::SHUT_DOWN,
        ] {
            let ev = make_quit_event().as_ref().unwrap();
            let reason_desc: *mut AnyObject =
                msg_send![class!(NSAppleEventDescriptor), descriptorWithEnumCode: code];
            let _: () = msg_send![
                ev,
                setAttributeDescriptor: reason_desc,
                forKeyword: mac_ae::QUIT_REASON_KEYWORD
            ];
            assert_eq!(mac::classify_apple_event(Some(ev)), QuitReason::SessionEnd);
        }

        // Parameter descriptor fallback with typeType (typeCodeValue).
        let param_ev = make_quit_event().as_ref().unwrap();
        let type_desc: *mut AnyObject =
            msg_send![class!(NSAppleEventDescriptor), descriptorWithTypeCode: mac_ae::SHUT_DOWN];
        let _: () = msg_send![
            param_ev,
            setParamDescriptor: type_desc,
            forKeyword: mac_ae::QUIT_REASON_KEYWORD
        ];
        assert_eq!(mac::classify_apple_event(Some(param_ev)), QuitReason::SessionEnd);

        // Unrecognized kAEQuitReason attribute -> Unknown.
        let unknown_ev = make_quit_event().as_ref().unwrap();
        let unknown_desc: *mut AnyObject = msg_send![
            class!(NSAppleEventDescriptor),
            descriptorWithEnumCode: u32::from_be_bytes(*b"quia")
        ];
        let _: () = msg_send![
            unknown_ev,
            setAttributeDescriptor: unknown_desc,
            forKeyword: mac_ae::QUIT_REASON_KEYWORD
        ];
        assert_eq!(mac::classify_apple_event(Some(unknown_ev)), QuitReason::Unknown);
    });
}

#[test]
fn win32_session_message_classification_handles_logoff_shutdown_and_cancel() {
    use win32_session::*;

    for lparam in [
        0,
        ENDSESSION_LOGOFF,
        ENDSESSION_CRITICAL,
        ENDSESSION_CLOSEAPP,
        ENDSESSION_LOGOFF | ENDSESSION_CRITICAL,
    ] {
        assert_eq!(
            classify_message(WM_QUERYENDSESSION, 0, lparam),
            SessionMessage::Query(QuitReason::SessionEnd),
            "WM_QUERYENDSESSION with lParam={lparam:#x} must report SessionEnd",
        );
        assert_eq!(
            classify_message(WM_ENDSESSION, 1, lparam),
            SessionMessage::End(QuitReason::SessionEnd),
            "WM_ENDSESSION(wParam=1) with lParam={lparam:#x} must report SessionEnd",
        );
        assert_eq!(
            classify_message(WM_ENDSESSION, 0, lparam),
            SessionMessage::Cancel,
            "WM_ENDSESSION(wParam=0) with lParam={lparam:#x} must cancel session end",
        );
    }

    assert_eq!(classify_message(0x0010 /* WM_CLOSE */, 0, 0), SessionMessage::Other);
}

#[test]
fn quit_state_machine_tracks_reason_preserves_across_exiting_and_resets_on_win32_cancel() {
    // 1. Windows WM_QUERYENDSESSION -> hooks run -> WM_ENDSESSION(wParam == 0) cancels cleanly.
    let s = State::Running;
    assert_eq!(s.reason(), None);

    let (s, eff) = step(s, Event::Start { ending: false, after: After::Exit, reason: QuitReason::SessionEnd });
    assert_eq!(s, State::Quitting { hooks: Hooks::Owed, after: After::Exit, reason: QuitReason::SessionEnd });
    assert_eq!(s.reason(), Some(QuitReason::SessionEnd));
    assert_eq!(eff, vec![Effect::RunHooks]);

    let (s, eff) = step(s, Event::HooksRan);
    assert_eq!(s, State::Quitting { hooks: Hooks::Ran, after: After::Exit, reason: QuitReason::SessionEnd });
    assert!(eff.is_empty());

    // Shutdown cancelled by another app or user (WM_ENDSESSION with wParam == 0): resets to Running.
    let (s, eff) = step(s, Event::Cancel);
    assert_eq!(s, State::Running);
    assert_eq!(s.reason(), None);
    assert!(eff.is_empty());

    // A later interactive user quit runs hooks again with QuitReason::User (no stale SessionEnd).
    let (s, eff) = step(s, Event::Start { ending: false, after: After::Exit, reason: QuitReason::User });
    assert_eq!(s, State::Quitting { hooks: Hooks::Owed, after: After::Exit, reason: QuitReason::User });
    assert_eq!(s.reason(), Some(QuitReason::User));
    assert_eq!(eff, vec![Effect::RunHooks]);

    // Follow-up Windows::exiting Start(Unknown) must not downgrade User to Unknown.
    let (s, eff) = step(s, Event::HooksRan);
    assert!(eff.is_empty());
    let (s, eff) = step(s, Event::Start { ending: false, after: After::Exit, reason: QuitReason::Unknown });
    assert_eq!(s, State::Quitting { hooks: Hooks::Ran, after: After::Exit, reason: QuitReason::User });
    assert!(eff.is_empty());

    let (s, eff) = step(s, Event::Exited);
    assert_eq!(s, State::Done { reason: QuitReason::User });
    assert_eq!(s.reason(), Some(QuitReason::User));
    assert!(eff.is_empty());
}

#[test]
fn quit_state_machine_session_end_closes_windows_and_survives_exiting_unknown() {
    // WM_QUERYENDSESSION -> HooksRan -> WM_ENDSESSION(w != 0) -> WindowsClosed -> Exited.
    let (s, eff) = step(State::Running, Event::Start { ending: false, after: After::Exit, reason: QuitReason::SessionEnd });
    assert_eq!(eff, vec![Effect::RunHooks]);
    let (s, _) = step(s, Event::HooksRan);
    let (s, eff) = step(s, Event::Start { ending: true, after: After::Exit, reason: QuitReason::SessionEnd });
    assert_eq!(eff, vec![Effect::CloseAndExit]);
    assert_eq!(s.reason(), Some(QuitReason::SessionEnd));
    let (s, eff) = step(s, Event::WindowsClosed);
    assert_eq!(s, State::Closed { reason: QuitReason::SessionEnd });
    assert!(eff.is_empty());
    // Further starts after Closed do not overwrite SessionEnd.
    let (s, eff) = step(s, Event::Start { ending: false, after: After::Relaunch, reason: QuitReason::User });
    assert_eq!(s, State::Closed { reason: QuitReason::SessionEnd });
    assert!(eff.is_empty());
    let (s, eff) = step(s, Event::Exited);
    assert_eq!(s, State::Done { reason: QuitReason::SessionEnd });
    assert!(eff.is_empty());
}

#[test]
fn quit_state_machine_session_end_clamps_relaunch_and_cancel_restores_fresh_relaunch() {
    // 1. macOS Start(Relaunch, User) followed by Start(ending: false, Exit, SessionEnd)
    //    clamps After to Exit and emits no Effect::Relaunch on Exited.
    let (s, eff) = step(
        State::Running,
        Event::Start { ending: false, after: After::Relaunch, reason: QuitReason::User },
    );
    assert_eq!(
        s,
        State::Quitting { hooks: Hooks::Owed, after: After::Relaunch, reason: QuitReason::User },
    );
    assert_eq!(eff, vec![Effect::RunHooks]);
    let (s, eff) = step(
        s,
        Event::Start { ending: false, after: After::Exit, reason: QuitReason::SessionEnd },
    );
    assert_eq!(
        s,
        State::Quitting { hooks: Hooks::Owed, after: After::Exit, reason: QuitReason::SessionEnd },
    );
    assert_eq!(eff, vec![Effect::RunHooks]);
    let (s, eff) = step(s, Event::Exited);
    assert_eq!(s, State::Done { reason: QuitReason::SessionEnd });
    assert!(eff.is_empty());

    // 2. Start(ending: false, Exit, SessionEnd) followed by Start(ending: false, Relaunch, User)
    //    stays clamped to After::Exit across both Hooks::Owed and Hooks::Ran, emitting vec![] on Exited.
    let (s, _) = step(
        State::Running,
        Event::Start { ending: false, after: After::Exit, reason: QuitReason::SessionEnd },
    );
    let (s, _) = step(
        s,
        Event::Start { ending: false, after: After::Relaunch, reason: QuitReason::User },
    );
    assert_eq!(
        s,
        State::Quitting { hooks: Hooks::Owed, after: After::Exit, reason: QuitReason::SessionEnd },
    );
    let (s, _) = step(s, Event::HooksRan);
    let (s, eff) = step(
        s,
        Event::Start { ending: false, after: After::Relaunch, reason: QuitReason::User },
    );
    assert_eq!(
        s,
        State::Quitting { hooks: Hooks::Ran, after: After::Exit, reason: QuitReason::SessionEnd },
    );
    assert!(eff.is_empty());
    let (s, eff) = step(s, Event::Exited);
    assert_eq!(s, State::Done { reason: QuitReason::SessionEnd });
    assert!(eff.is_empty());

    // 3. Running -> Start(Relaunch, SessionEnd) clamps immediately, and Exited defense-in-depth
    //    never emits Effect::Relaunch when reason is SessionEnd.
    let (s, _) = step(
        State::Running,
        Event::Start { ending: false, after: After::Relaunch, reason: QuitReason::SessionEnd },
    );
    assert_eq!(
        s,
        State::Quitting { hooks: Hooks::Owed, after: After::Exit, reason: QuitReason::SessionEnd },
    );
    let (s, eff) = step(
        State::Quitting { hooks: Hooks::Ran, after: After::Relaunch, reason: QuitReason::SessionEnd },
        Event::Exited,
    );
    assert_eq!(s, State::Done { reason: QuitReason::SessionEnd });
    assert!(eff.is_empty());

    // 4. Windows Event::Cancel after SessionEnd resets to Running so a later Start(Relaunch, User)
    //    emits vec![Effect::Relaunch] on Exited.
    let (s, _) = step(
        State::Running,
        Event::Start { ending: false, after: After::Exit, reason: QuitReason::SessionEnd },
    );
    let (s, eff) = step(s, Event::Cancel);
    assert_eq!(s, State::Running);
    assert!(eff.is_empty());
    let (s, eff) = step(
        s,
        Event::Start { ending: false, after: After::Relaunch, reason: QuitReason::User },
    );
    assert_eq!(
        s,
        State::Quitting { hooks: Hooks::Owed, after: After::Relaunch, reason: QuitReason::User },
    );
    assert_eq!(eff, vec![Effect::RunHooks]);
    let (s, eff) = step(s, Event::Exited);
    assert_eq!(s, State::Done { reason: QuitReason::User });
    assert_eq!(eff, vec![Effect::Relaunch]);
}

#[test]
fn scoped_quit_reports_request_and_quitting_and_restores_on_drop_or_panic() {
    assert!(!quitting());
    assert_eq!(quit_reason(), None);
    assert!(!session_ending());

    with_scoped_quit(ScopedQuit::Request(QuitReason::SessionEnd), || {
        assert!(!quitting(), "quitting() must stay false during on_quit_request");
        assert_eq!(quit_reason(), Some(QuitReason::SessionEnd));
        assert!(session_ending());
    });

    assert!(!quitting());
    assert_eq!(quit_reason(), None);
    assert!(!session_ending());

    with_scoped_quit(ScopedQuit::Quitting(QuitReason::User), || {
        assert!(quitting());
        assert_eq!(quit_reason(), Some(QuitReason::User));
        assert!(!session_ending());
    });

    let panicked = std::panic::catch_unwind(|| {
        with_scoped_quit(ScopedQuit::Request(QuitReason::SessionEnd), || {
            assert!(session_ending());
            panic!("simulated hook panic");
        });
    });
    assert!(panicked.is_err());
    assert!(!quitting());
    assert_eq!(quit_reason(), None);
    assert!(!session_ending());
}

#[test]
fn fast_exit_sequence_hides_before_last_by_default_and_after_last_when_deferred() {
    let normal = std::cell::RefCell::new(Vec::new());
    process::run_fast_exit_sequence(
        false,
        || normal.borrow_mut().push("hide"),
        || normal.borrow_mut().push("teardown"),
        || normal.borrow_mut().push("last"),
    );
    assert_eq!(*normal.borrow(), vec!["hide", "teardown", "last"]);

    let handoff = std::cell::RefCell::new(Vec::new());
    process::run_fast_exit_sequence(
        true,
        || handoff.borrow_mut().push("hide"),
        || handoff.borrow_mut().push("teardown"),
        || handoff.borrow_mut().push("last"),
    );
    assert_eq!(*handoff.borrow(), vec!["teardown", "last", "hide"]);
}

#[cfg(target_os = "macos")]
mod mac_fast_exit_tests {
    crate::testing::register_main_thread_tests!(
        order_out_own_windows_is_safe_off_main_and_without_nsapp
            => order_out_own_windows_is_safe_off_main_and_without_nsapp_on_main,
    );

    #[test]
    fn order_out_own_windows_is_safe_off_main_and_without_nsapp() {
        crate::testing::on_main();
    }

    #[allow(unsafe_code)]
    fn order_out_own_windows_is_safe_off_main_and_without_nsapp_on_main(
        _mtm: crate::testing::MainThreadMarker,
    ) {
        // Off the main thread: always a no-op (guarded by `MainThreadMarker::new()`).
        std::thread::spawn(super::super::mac::order_out_own_windows)
            .join()
            .expect("off-main order_out_own_windows must not panic");

        // TODO(rune-objc): pass `MainThreadMarker` (or drop it) once
        // `platform::macos::appearance::existing_shared_app` migrates off `objc2`.
        // SAFETY: `MainThreadMarker` proves we are on the main thread.
        let mtm = unsafe { objc2::MainThreadMarker::new_unchecked() };
        // On the real main thread: must never initialize `NSApp` when nil.
        let had_app = crate::platform::macos::appearance::existing_shared_app(mtm).is_some();
        super::super::mac::order_out_own_windows();
        let has_app = crate::platform::macos::appearance::existing_shared_app(mtm).is_some();
        assert_eq!(had_app, has_app, "order_out_own_windows must not initialize NSApplication");
    }
}
