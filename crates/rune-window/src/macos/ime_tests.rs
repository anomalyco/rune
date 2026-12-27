//! Unit tests for macOS [`MacosIme`] purpose handling and auto-repeat IME routing.

use super::ime::{ImeState, InsertTextAction, MacosIme, should_defer_option_dead_key, single_dead_key_accent};
use crate::window::ImePurpose;

#[test]
fn terminal_routes_initial_press_and_bypasses_unmarked_repeat() {
    let mut ime = MacosIme::default();
    ime.set_purpose(ImePurpose::Terminal);

    // Initial keyDown routes through IME so CJK and dead keys still work.
    assert!(ime.should_route_key_down_to_ime(true, false, false));

    // Unmarked repeat bypasses IME in both Disabled and Ground states and forwards KeyboardInput.
    assert!(!ime.should_route_key_down_to_ime(true, true, false));
    let frame = ime.begin_key_down();
    assert!(ime.finish_key_down(frame, false));

    assert!(ime.set_marked_text(false));
    assert_eq!(ime.state(), ImeState::Ground);
    assert!(!ime.should_route_key_down_to_ime(true, true, false));
}

#[test]
fn terminal_routes_repeat_while_marked_text_or_composition_is_active() {
    let mut ime = MacosIme::default();
    ime.set_purpose(ImePurpose::Terminal);

    assert!(ime.set_marked_text(true));
    assert_eq!(ime.state(), ImeState::Preedit);
    assert!(ime.should_route_key_down_to_ime(true, true, true));
    assert!(ime.should_route_key_down_to_ime(true, true, false));

    // If doCommandBySelector: resets state to Ground while marked text remains, keep routing.
    let frame = ime.begin_key_down();
    assert!(ime.do_command_by_selector(true, false));
    assert_eq!(ime.state(), ImeState::Ground);
    assert!(ime.should_route_key_down_to_ime(true, true, true));
    assert!(ime.finish_key_down(frame, true));

    // Nested repeat while state is Committed (before outer finish_key_down) also stays routed.
    assert!(!ime.set_marked_text(true));
    let outer = ime.begin_key_down();
    assert_eq!(ime.insert_text(true, "あ"), InsertTextAction::CommitMarked);
    assert_eq!(ime.state(), ImeState::Committed);
    assert!(ime.should_route_key_down_to_ime(true, true, false));
    assert!(!ime.finish_key_down(outer, true));
}

#[test]
fn disable_preserves_terminal_purpose_across_blur_and_input_source_change() {
    let mut ime = MacosIme::default();
    ime.set_purpose(ImePurpose::Terminal);
    assert!(ime.set_marked_text(false));

    assert!(ime.disable());
    assert_eq!(ime.state(), ImeState::Disabled);
    assert!(!ime.should_route_key_down_to_ime(false, false, false));
    assert!(!ime.should_route_key_down_to_ime(false, true, false));

    // After refocus re-enables IME without resending SetPurpose, repeats still bypass IME.
    assert!(ime.should_route_key_down_to_ime(true, false, false));
    assert!(!ime.should_route_key_down_to_ime(true, true, false));

    assert!(ime.set_marked_text(false));
    assert!(ime.on_input_source_changed(false));
    assert!(!ime.should_route_key_down_to_ime(true, true, false));
}

#[test]
fn normal_and_password_purposes_keep_routing_repeats_to_ime() {
    let mut ime = MacosIme::default();
    assert!(ime.should_route_key_down_to_ime(true, true, false));
    assert!(!ime.should_route_key_down_to_ime(false, true, false));

    ime.set_purpose(ImePurpose::Terminal);
    assert!(!ime.should_route_key_down_to_ime(true, true, false));

    ime.set_purpose(ImePurpose::Password);
    assert!(ime.should_route_key_down_to_ime(true, true, false));

    ime.set_purpose(ImePurpose::Normal);
    assert!(ime.should_route_key_down_to_ime(true, true, false));
}

#[test]
fn option_dead_key_deferral_matches_only_fresh_unmapped_option_dead_keys() {
    assert!(should_defer_option_dead_key(false, false, true, false, false, false, Some("")));
    assert!(should_defer_option_dead_key(false, false, true, false, false, false, None));
    // Already composing, repeat, non-Option, Ctrl/Cmd, OptionAsAlt, or printable Option+O stay as-is.
    assert!(!should_defer_option_dead_key(true, false, true, false, false, false, Some("")));
    assert!(!should_defer_option_dead_key(false, true, true, false, false, false, Some("")));
    assert!(!should_defer_option_dead_key(false, false, false, false, false, false, Some("")));
    assert!(!should_defer_option_dead_key(false, false, true, true, false, false, Some("")));
    assert!(!should_defer_option_dead_key(false, false, true, false, true, false, Some("")));
    assert!(!should_defer_option_dead_key(false, false, true, false, false, true, Some("")));
    assert!(!should_defer_option_dead_key(false, false, true, false, false, false, Some("ø")));

    assert_eq!(single_dead_key_accent("´"), Some('´'));
    assert_eq!(single_dead_key_accent("˜"), Some('˜'));
    assert_eq!(single_dead_key_accent(""), None);
    assert_eq!(single_dead_key_accent("ab"), None);
    assert_eq!(single_dead_key_accent("\n"), None);
}

#[test]
#[allow(unsafe_code)]
fn quoted_keystroke_binding_registration_disables_default_without_clobbering_user_or_other_defaults() {
    use rune_objc::foundation::{NSDictionary, NSNumber, NSUserDefaults};
    use rune_objc::{AnyObject, NSString, Retained, autoreleasepool, msg_send};

    use super::objc::is_kind_of;
    use super::view_ime::{
        QUOTED_KEYSTROKE_BINDING_KEY, disable_default_quoted_keystroke_binding_in,
    };

    struct SuiteGuard {
        name: NSString,
        defaults: Retained<NSUserDefaults>,
    }
    impl Drop for SuiteGuard {
        fn drop(&mut self) {
            // SAFETY: `self.defaults` and `self.name` are valid Foundation instances.
            unsafe {
                let (): () = msg_send![
                    &*self.defaults,
                    removePersistentDomainForName: self.name.as_objc_ptr()
                ];
            }
        }
    }

    autoreleasepool(|| {
        let name = NSString::from_str(&format!(
            "co.anomaly.rune.ime-quoted-keystroke-test.{}",
            std::process::id(),
        ));
        let defaults = NSUserDefaults::with_suite_name(Some(&name)).expect("initWithSuiteName:");
        let guard = SuiteGuard { name, defaults };

        // Register an unrelated default first to verify registerDefaults: merges rather than replaces.
        let other_key = NSString::from_str("RuneQuotedKeystrokeMergeProbe");
        let other_val = NSNumber::new_bool(true);
        // SAFETY: `other_key` is a valid `NSString` and `other_val` is a valid `NSNumber`.
        let other_dict = unsafe {
            NSDictionary::from_pairs(&[other_key.as_objc_ptr()], &[other_val.as_objc_ptr().cast_const()])
        };
        // SAFETY: Property-list dictionary passed to `registerDefaults:`.
        unsafe { guard.defaults.register_defaults(&other_dict) };

        disable_default_quoted_keystroke_binding_in(&guard.defaults);

        let key = NSString::from_str(QUOTED_KEYSTROKE_BINDING_KEY);
        let reg_domain_name = NSString::from_str("NSRegistrationDomain");
        // SAFETY: `volatileDomainForName:` returns a `+0` `NSDictionary *` or null.
        let reg_raw: *mut NSDictionary = unsafe {
            msg_send![&*guard.defaults, volatileDomainForName: reg_domain_name.as_objc_ptr()]
        };
        // SAFETY: Retains the `+0` dictionary returned by `volatileDomainForName:`.
        let reg = unsafe { Retained::retain_raw(reg_raw) }
            .expect("NSRegistrationDomain must exist after registerDefaults:");
        let registered = reg
            .object_for_str_key(&key)
            .expect("NSQuotedKeystrokeBinding must be registered in NSRegistrationDomain");
        assert!(is_kind_of(&registered, rune_objc::class!(NSString)));
        // SAFETY: Verified `isKindOfClass: NSString` immediately above.
        let registered_str = unsafe { NSString::read_ptr(registered.as_ptr()) };
        assert_eq!(registered_str, "");
        assert!(
            guard.defaults.bool_for_key(&other_key),
            "existing registration-domain defaults must survive registerDefaults: merge",
        );

        // An explicit user setting in the suite/app domain must win over the registered empty string.
        let user_binding = NSString::from_str("^v");
        // SAFETY: `user_binding` is a live toll-free bridged `NSString` property-list value.
        let user_obj: &AnyObject = unsafe { &*user_binding.as_objc_ptr() };
        // SAFETY: `user_obj` is a valid property-list `NSString`.
        unsafe { guard.defaults.set_object_for_key(Some(user_obj), &key) };

        disable_default_quoted_keystroke_binding_in(&guard.defaults);
        assert_eq!(
            guard.defaults.string_for_key(&key).map(|s| s.to_string_utf8()),
            Some("^v".to_owned()),
            "explicit user NSQuotedKeystrokeBinding must override registration domain",
        );
    });
}

#[test]
fn lazy_input_context_activates_when_responder_becomes_active_while_allowed() {
    use super::ime::{InputContextAction, LazyInputContext};

    let mut ctx = LazyInputContext::default();
    // Enabling IME before the window is key / view is first responder defers activation.
    assert_eq!(ctx.on_ime_allowed_changed(true, false), InputContextAction::None);
    assert!(!ctx.is_created());

    // Becoming first responder in a non-key window or while IME is disallowed stays deferred.
    assert_eq!(ctx.on_responder_activated(true, false), InputContextAction::None);
    assert_eq!(ctx.on_responder_activated(false, true), InputContextAction::None);

    // Becoming active first responder in a key window while IME is allowed activates the context.
    assert_eq!(ctx.on_responder_activated(true, true), InputContextAction::Activate);
    ctx.mark_created();
    assert_eq!(ctx.on_responder_activated(true, true), InputContextAction::Activate);
    assert_eq!(ctx.on_responder_activated(false, true), InputContextAction::None);
}

#[test]
fn standalone_character_palette_insert_text_commits_directly_without_marked_text() {
    let mut ime = MacosIme::default();
    assert_eq!(ime.state(), ImeState::Disabled);
    for emoji in ["😀", "👍🏽", "❤️", "👨‍👩‍👧"] {
        assert_eq!(ime.insert_text(false, emoji), InsertTextAction::CommitDirect);
    }
    assert!(ime.set_marked_text(false));
    assert_eq!(ime.state(), ImeState::Ground);
    assert_eq!(ime.insert_text(false, "😀"), InsertTextAction::CommitDirect);
    assert_eq!(ime.insert_text(false, ""), InsertTextAction::None);
}
