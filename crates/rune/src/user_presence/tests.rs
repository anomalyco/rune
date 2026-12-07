use super::*;
use crate::platform::android::presence::{
    self, AndroidAuthMode, PresenceStep, STATUS_CANCELLED, STATUS_FAILED, STATUS_LOCKED_OUT,
    STATUS_NOT_ENROLLED, STATUS_OK, STATUS_UNAVAILABLE, codes,
};
use crate::runtime::{Env, Runtime};
use crate::{Cx, El, el};

#[derive(Default)]
struct Vault {
    answers: Vec<UserPresenceResult>,
}

fn empty_view(_: &Vault, _: &mut Cx<Vault>) -> El {
    el().size(120.0, 60.0)
}

fn new_rt() -> Runtime<Vault> {
    let mut rt = Runtime::new(Vault::default(), empty_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn size_invariants_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn options_defaults_builders_and_effective_cancel() {
    let def = UserPresenceOptions::default();
    assert!(def.reason.is_empty());
    assert_eq!(def.cancel, None);
    assert!(def.allow_device_credential);
    assert_eq!(def.effective_cancel(), None);

    // Default allow_device_credential == true suppresses cancel so Android API 29+/30+
    // BiometricPrompt never receives setNegativeButton alongside device-credential fallback.
    let with_cred = UserPresenceOptions::new("Unlock the vault").cancel("Cancel");
    assert!(with_cred.allow_device_credential);
    assert_eq!(with_cred.cancel.as_deref(), Some("Cancel"));
    assert_eq!(with_cred.effective_cancel(), None);
    assert_eq!(with_cred.validate(), Ok(()));

    // Biometric-only preserves trimmed cancel label.
    let bio_only = UserPresenceOptions::new("Unlock the vault")
        .allow_device_credential(false)
        .cancel("  Use password  ");
    assert!(!bio_only.allow_device_credential);
    assert_eq!(bio_only.effective_cancel(), Some("Use password"));
    assert_eq!(bio_only.validate(), Ok(()));

    // Biometric-only without explicit cancel is valid (Android uses android.R.string.cancel).
    let bio_default_cancel = UserPresenceOptions::new("Unlock").allow_device_credential(false);
    assert_eq!(bio_default_cancel.effective_cancel(), None);
    assert_eq!(bio_default_cancel.validate(), Ok(()));
}

#[test]
fn options_validation_rejects_empty_reason_nul_bytes_and_blank_biometric_cancel() {
    assert!(matches!(
        UserPresenceOptions::new("").validate(),
        Err(UserPresenceError::Failed(msg)) if msg.contains("reason")
    ));
    assert!(matches!(
        UserPresenceOptions::new("   \t\n ").validate(),
        Err(UserPresenceError::Failed(msg)) if msg.contains("reason")
    ));
    assert!(matches!(
        UserPresenceOptions::new("Unlock\0now").validate(),
        Err(UserPresenceError::Failed(msg)) if msg.contains("NUL")
    ));
    assert!(matches!(
        UserPresenceOptions::new("Unlock").cancel("No\0way").validate(),
        Err(UserPresenceError::Failed(msg)) if msg.contains("NUL")
    ));
    assert!(matches!(
        UserPresenceOptions::new("Unlock")
            .allow_device_credential(false)
            .cancel("   ")
            .validate(),
        Err(UserPresenceError::Failed(msg)) if msg.contains("cancel")
    ));
    // When allow_device_credential is true, a blank cancel label is suppressed by
    // effective_cancel() and never sent to BiometricPrompt.
    assert_eq!(
        UserPresenceOptions::new("Unlock").cancel("   ").validate(),
        Ok(())
    );
}

#[test]
fn error_variants_are_distinct_and_display_meaningfully() {
    let errors = [
        UserPresenceError::Unavailable,
        UserPresenceError::NotEnrolled,
        UserPresenceError::Cancelled,
        UserPresenceError::LockedOut,
        UserPresenceError::Failed("sensor reset".into()),
    ];
    for (i, a) in errors.iter().enumerate() {
        assert!(!a.to_string().is_empty());
        let _: &dyn std::error::Error = a;
        for (j, b) in errors.iter().enumerate() {
            assert_eq!(i == j, a == b);
        }
    }
    assert_eq!(
        UserPresenceError::Failed("sensor reset".into()).to_string(),
        "sensor reset"
    );
}

#[test]
fn headless_resolver_covers_success_cancel_errors_and_timeout() {
    let cases = [
        Ok(()),
        Err(UserPresenceError::Cancelled),
        Err(UserPresenceError::Unavailable),
        Err(UserPresenceError::NotEnrolled),
        Err(UserPresenceError::LockedOut),
        Err(UserPresenceError::Failed("sensor error".into())),
        Err(UserPresenceError::Failed("authentication timed out".into())),
    ];

    let mut rt = new_rt();
    // Resolving when idle fails cleanly.
    assert!(matches!(
        rt.resolve_user_presence(Ok(())),
        Err(UserPresenceError::Failed(msg)) if msg.contains("no user-presence")
    ));

    for expected in cases {
        rt.update(|_, tx| {
            tx.request_user_presence(UserPresenceOptions::new("Unlock"), |s: &mut Vault, res, _| {
                s.answers.push(res);
            });
        });
        assert!(rt.user_presence().is_some());
        rt.resolve_user_presence(expected.clone()).expect("open prompt resolves");
        assert!(rt.user_presence().is_none());
        assert!(rt.core().keys_queued(), "resolved answer wakes next frame");
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.answers.pop(), Some(expected));
    }
}

#[test]
fn headless_tree_json_omits_cancel_when_device_credential_allowed() {
    let mut rt = new_rt();
    rt.update(|_, tx| {
        tx.request_user_presence(
            UserPresenceOptions::new("  Unlock vault  ").cancel("Cancel"),
            |s: &mut Vault, res, _| s.answers.push(res),
        );
    });
    assert_eq!(
        rt.user_presence_json().unwrap(),
        serde_json::json!({
            "reason": "Unlock vault",
            "allowDeviceCredential": true,
        })
    );
    rt.resolve_user_presence(Ok(())).unwrap();
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| {
        tx.request_user_presence(
            UserPresenceOptions::new("Sign tx")
                .allow_device_credential(false)
                .cancel("  Abort  "),
            |s: &mut Vault, res, _| s.answers.push(res),
        );
    });
    assert_eq!(
        rt.user_presence_json().unwrap(),
        serde_json::json!({
            "reason": "Sign tx",
            "allowDeviceCredential": false,
            "cancel": "Abort",
        })
    );
}

#[test]
fn request_id_fencing_ignores_stale_zero_future_and_duplicate_answers() {
    let mut rt = new_rt();
    rt.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("First"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    let (id1, opts1) = rt.core_mut().take_user_presence().expect("first request taken");
    assert_eq!(opts1.reason, "First");
    // Already Showing: repeated take_user_presence returns None.
    assert!(rt.core_mut().take_user_presence().is_none());

    // Zero and future/wrong ids are rejected and leave request #1 active.
    assert!(!rt.core_mut().answer_user_presence(0, Ok(())));
    assert!(!rt.core_mut().answer_user_presence(id1 + 1, Ok(())));
    assert!(!rt.core_mut().answer_user_presence(999, Err(UserPresenceError::Cancelled)));
    assert!(rt.user_presence().is_some());

    // Exact id resolves request #1 once.
    assert!(rt.core_mut().answer_user_presence(id1, Ok(())));
    assert!(rt.user_presence().is_none());
    // Duplicate answer for id1 is rejected.
    assert!(!rt.core_mut().answer_user_presence(id1, Err(UserPresenceError::Cancelled)));

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.answers, vec![Ok(())]);

    // Second request receives a strictly greater id; late answer for id1 cannot touch id2.
    rt.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Second"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    let (id2, _) = rt.core_mut().take_user_presence().expect("second request taken");
    assert!(id2 > id1);
    assert!(!rt.core_mut().answer_user_presence(id1, Err(UserPresenceError::LockedOut)));
    assert!(rt.user_presence().is_some());
    assert!(rt.core_mut().answer_user_presence(id2, Err(UserPresenceError::NotEnrolled)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.answers, vec![Ok(()), Err(UserPresenceError::NotEnrolled)]);
}

#[test]
fn second_concurrent_request_fails_busy_without_disturbing_active_prompt() {
    let mut rt = new_rt();
    rt.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Primary"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
        tx.request_user_presence(UserPresenceOptions::new("Duplicate"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    assert_eq!(rt.user_presence().unwrap().reason, "Primary");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.answers.len(), 1);
    assert!(matches!(
        &rt.state.answers[0],
        Err(UserPresenceError::Failed(msg)) if msg.contains("already open")
    ));
    // Primary prompt is still open and can still succeed.
    rt.resolve_user_presence(Ok(())).unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.answers.last(), Some(&Ok(())));
}

#[test]
fn invalid_request_answers_failed_without_displacing_open_prompt() {
    let mut rt = new_rt();
    rt.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Open"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
        tx.request_user_presence(UserPresenceOptions::new("   "), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    assert_eq!(rt.user_presence().unwrap().reason, "Open");
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.answers.as_slice(),
        [Err(UserPresenceError::Failed(msg))] if msg.contains("reason")
    ));
    rt.resolve_user_presence(Ok(())).unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.answers.len(), 2);
    assert_eq!(rt.state.answers[1], Ok(()));
}

#[test]
fn cloned_tx_delivers_request_once() {
    let mut rt = new_rt();
    rt.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Once"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
        let _clone = tx.clone();
    });
    assert_eq!(rt.user_presence().unwrap().reason, "Once");
    rt.resolve_user_presence(Ok(())).unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.answers, vec![Ok(())]);
}

#[test]
fn non_android_hosts_overlays_and_default_embedded_views_return_unavailable() {
    // 1. Desktop / web frame hook (`refuse_user_presence`).
    let mut rt = new_rt();
    rt.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Desktop"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    assert!(rt.core_mut().refuse_user_presence());
    assert!(!rt.core_mut().refuse_user_presence());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.answers, vec![Err(UserPresenceError::Unavailable)]);

    // 2. Overlay refuses immediately.
    let mut ov = new_rt();
    ov.core_mut().host.native_overlay = true;
    ov.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Overlay"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    assert!(ov.user_presence().is_none());
    ov.frame(1.0 / 60.0);
    assert_eq!(ov.state.answers, vec![Err(UserPresenceError::Unavailable)]);

    // 3. Default embedded host (including iOS in v1): user_presence_host == false -> Unavailable.
    let mut emb = new_rt();
    emb.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("iOS"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    {
        let (core, mut app) = emb.split_mut();
        crate::platform::embed_frame::flush_requests_with(core, &mut app, false);
    }
    assert!(emb.user_presence().is_none());
    emb.frame(1.0 / 60.0);
    assert_eq!(emb.state.answers, vec![Err(UserPresenceError::Unavailable)]);

    // 4. Android embedded host opt-in: user_presence_host == true keeps request pending.
    let mut android = new_rt();
    android.core_mut().host.user_presence_host = true;
    android.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Android"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    {
        let (core, mut app) = android.split_mut();
        crate::platform::embed_frame::flush_requests_with(core, &mut app, false);
    }
    assert!(android.user_presence().is_some());
}

#[test]
fn cancel_user_presence_drains_callbacks_and_bounds_re_request_loops() {
    let mut rt = new_rt();
    rt.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Leaving"), |s: &mut Vault, res, _| {
            s.answers.push(res);
        });
    });
    // Move to Showing, then cancel (as on pause/close/destroy).
    let (id, _) = rt.core_mut().take_user_presence().unwrap();
    rt.cancel_user_presence();
    assert!(rt.user_presence().is_none());
    assert_eq!(rt.state.answers, vec![Err(UserPresenceError::Cancelled)]);
    // Late host answer after cancel is ignored.
    assert!(!rt.core_mut().answer_user_presence(id, Ok(())));

    // Pathological callback that re-requests on every cancel is bounded cleanly at 64 rounds.
    fn spam(s: &mut Vault, res: UserPresenceResult, tx: &mut Tx) {
        s.answers.push(res);
        tx.request_user_presence(UserPresenceOptions::new("Again"), spam);
    }
    let mut loop_rt = new_rt();
    loop_rt.update(|_, tx| {
        tx.request_user_presence(UserPresenceOptions::new("Again"), spam);
    });
    loop_rt.cancel_user_presence();
    assert_eq!(loop_rt.state.answers.len(), 64);
    assert!(loop_rt.user_presence().is_none());
}

#[test]
fn android_presence_planner_api_matrix_and_jni_decoding() {
    // API 30+: setAllowedAuthenticators; negative button strictly forbidden when credential allowed.
    assert_eq!(
        presence::plan_android_api_mode(35, true),
        AndroidAuthMode::BiometricPromptApi30 {
            allow_device_credential: true,
            use_negative_button: false,
        }
    );
    assert_eq!(
        presence::plan_android_api_mode(30, false),
        AndroidAuthMode::BiometricPromptApi30 {
            allow_device_credential: false,
            use_negative_button: true,
        }
    );
    // API 29: setDeviceCredentialAllowed(true) without negative button; biometric-only with it.
    assert_eq!(
        presence::plan_android_api_mode(29, true),
        AndroidAuthMode::BiometricPromptApi29 {
            allow_device_credential: true,
            use_negative_button: false,
        }
    );
    assert_eq!(
        presence::plan_android_api_mode(29, false),
        AndroidAuthMode::BiometricPromptApi29 {
            allow_device_credential: false,
            use_negative_button: true,
        }
    );
    // API 28: KeyguardManager for device credential; BiometricPrompt for biometric-only.
    assert_eq!(presence::plan_android_api_mode(28, true), AndroidAuthMode::KeyguardCredential);
    assert_eq!(presence::plan_android_api_mode(28, false), AndroidAuthMode::BiometricPromptApi28);
    // API 26-27: KeyguardManager for device credential; Unavailable (no downgrade) for biometric-only.
    assert_eq!(presence::plan_android_api_mode(27, true), AndroidAuthMode::KeyguardCredential);
    assert_eq!(presence::plan_android_api_mode(27, false), AndroidAuthMode::Unavailable);
    assert_eq!(presence::plan_android_api_mode(26, true), AndroidAuthMode::KeyguardCredential);
    assert_eq!(presence::plan_android_api_mode(26, false), AndroidAuthMode::Unavailable);
    assert_eq!(presence::plan_android_api_mode(25, true), AndroidAuthMode::Unavailable);

    // BiometricPrompt error-code mapping.
    assert_eq!(presence::map_biometric_error_code(codes::CANCELED, ""), UserPresenceError::Cancelled);
    assert_eq!(presence::map_biometric_error_code(codes::USER_CANCELED, ""), UserPresenceError::Cancelled);
    assert_eq!(presence::map_biometric_error_code(codes::NO_BIOMETRICS, ""), UserPresenceError::NotEnrolled);
    assert_eq!(presence::map_biometric_error_code(codes::NO_DEVICE_CREDENTIAL, ""), UserPresenceError::NotEnrolled);
    assert_eq!(presence::map_biometric_error_code(codes::HW_UNAVAILABLE, ""), UserPresenceError::Unavailable);
    assert_eq!(presence::map_biometric_error_code(codes::HW_NOT_PRESENT, ""), UserPresenceError::Unavailable);
    assert_eq!(presence::map_biometric_error_code(codes::SECURITY_UPDATE_REQUIRED, ""), UserPresenceError::Unavailable);
    assert_eq!(presence::map_biometric_error_code(codes::LOCKOUT, ""), UserPresenceError::LockedOut);
    assert_eq!(presence::map_biometric_error_code(codes::LOCKOUT_PERMANENT, ""), UserPresenceError::LockedOut);
    assert_eq!(
        presence::map_biometric_error_code(codes::TIMEOUT, ""),
        UserPresenceError::Failed("authentication timed out".into())
    );
    assert_eq!(
        presence::map_biometric_error_code(codes::TIMEOUT, "sensor timed out"),
        UserPresenceError::Failed("sensor timed out".into())
    );
    assert_eq!(
        presence::map_biometric_error_code(codes::UNABLE_TO_PROCESS, "dirty sensor"),
        UserPresenceError::Failed("dirty sensor".into())
    );
    assert_eq!(
        presence::map_biometric_error_code(codes::NO_SPACE, ""),
        UserPresenceError::Failed("authentication failed (4)".into())
    );
    assert_eq!(
        presence::map_biometric_error_code(codes::VENDOR, "oem err"),
        UserPresenceError::Failed("oem err".into())
    );

    // JNI wire status decoder.
    assert_eq!(presence::decode_jni_status(STATUS_OK, None), Ok(()));
    assert_eq!(presence::decode_jni_status(STATUS_UNAVAILABLE, None), Err(UserPresenceError::Unavailable));
    assert_eq!(presence::decode_jni_status(STATUS_NOT_ENROLLED, None), Err(UserPresenceError::NotEnrolled));
    assert_eq!(presence::decode_jni_status(STATUS_CANCELLED, None), Err(UserPresenceError::Cancelled));
    assert_eq!(presence::decode_jni_status(STATUS_LOCKED_OUT, None), Err(UserPresenceError::LockedOut));
    assert_eq!(
        presence::decode_jni_status(STATUS_FAILED, Some("  boom  ".into())),
        Err(UserPresenceError::Failed("boom".into()))
    );
    assert!(matches!(
        presence::decode_jni_status(STATUS_FAILED, Some("   ".into())),
        Err(UserPresenceError::Failed(msg)) if !msg.is_empty()
    ));
    assert!(matches!(
        presence::decode_jni_status(99, None),
        Err(UserPresenceError::Failed(msg)) if msg.contains("99")
    ));

    // End-to-end take_presence / deliver_presence with cancel suppression & fencing.
    let mut rt = new_rt();
    rt.core_mut().host.user_presence_host = true;
    rt.update(|_, tx| {
        tx.request_user_presence(
            UserPresenceOptions::new("  Unlock  ").cancel("Should be suppressed"),
            |s: &mut Vault, res, _| s.answers.push(res),
        );
    });
    let PresenceStep::Start(req) = presence::take_presence(rt.core_mut()) else {
        panic!("expected PresenceStep::Start");
    };
    assert_eq!(req.reason, "Unlock");
    assert_eq!(req.cancel, None, "cancel must be omitted when allow_device_credential is true");
    assert!(req.allow_device_credential);
    assert_eq!(presence::take_presence(rt.core_mut()), PresenceStep::None);
    assert!(!presence::deliver_presence(rt.core_mut(), req.id + 42, Ok(())));
    assert!(presence::deliver_presence(rt.core_mut(), req.id, Ok(())));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.answers, vec![Ok(())]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_script_parses_user_presence_events() {
    let raw = serde_json::json!([
        {"t": 0.1, "type": "user-presence", "status": "ok"},
        {"t": 0.2, "type": "user-presence", "status": "cancelled"},
        {"t": 0.3, "type": "user-presence", "status": "unavailable"},
        {"t": 0.4, "type": "user-presence", "status": "not-enrolled"},
        {"t": 0.5, "type": "user-presence", "status": "locked-out"},
        {"t": 0.6, "type": "user-presence", "status": "timeout"},
        {"t": 0.7, "type": "user-presence", "status": "failed", "message": "bad hardware"},
        {"t": 0.8, "type": "user-presence-cancel"}
    ]);
    let events = crate::tooling::try_parse_script(raw).expect("valid script");
    let results: Vec<_> = events
        .into_iter()
        .map(|ev| match ev.public().event {
            crate::tooling::ScriptEvent::UserPresence(r) => r,
            other => panic!("unexpected script event: {other:?}"),
        })
        .collect();
    assert_eq!(
        results,
        vec![
            Ok(()),
            Err(UserPresenceError::Cancelled),
            Err(UserPresenceError::Unavailable),
            Err(UserPresenceError::NotEnrolled),
            Err(UserPresenceError::LockedOut),
            Err(UserPresenceError::Failed("authentication timed out".into())),
            Err(UserPresenceError::Failed("bad hardware".into())),
            Err(UserPresenceError::Cancelled),
        ]
    );
    let bad = serde_json::json!([{"t": 0.1, "type": "user-presence", "status": "bogus"}]);
    assert!(crate::tooling::try_parse_script(bad).is_err());
    let missing_status = serde_json::json!([{"t": 0.1, "type": "user-presence"}]);
    assert!(crate::tooling::try_parse_script(missing_status).is_err());
    let bad_msg = serde_json::json!([{"t": 0.1, "type": "user-presence", "status": "failed", "message": 123}]);
    assert!(crate::tooling::try_parse_script(bad_msg).is_err());
}
