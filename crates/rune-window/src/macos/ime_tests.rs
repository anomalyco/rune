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

#[test]
fn unmark_text_commits_insertable_text_and_tracks_key_down_phase() {
    use super::ime::UnmarkTextAction;

    let mut ime = MacosIme::default();
    assert_eq!(ime.unmark_text("にほ"), UnmarkTextAction::None);
    assert_eq!(ime.state(), ImeState::Disabled);
    ime.discard_marked_text();
    assert_eq!(ime.state(), ImeState::Disabled);

    // Idle unmarkText commits non-empty insertable text and clears empty/control text.
    assert!(ime.set_marked_text(true));
    assert_eq!(ime.unmark_text("にほ"), UnmarkTextAction::Commit);
    assert_eq!(ime.state(), ImeState::Ground);

    assert!(!ime.set_marked_text(true));
    assert_eq!(ime.unmark_text(""), UnmarkTextAction::ClearOnly);
    assert_eq!(ime.state(), ImeState::Ground);

    for rejected in ["\n", "\r\n", "\x1b", "a\0b"] {
        assert!(!ime.set_marked_text(true));
        assert_eq!(ime.unmark_text(rejected), UnmarkTextAction::ClearOnly);
        assert_eq!(ime.state(), ImeState::Ground);
    }

    // Inside keyDown:, unmarkText commits and suppresses the key unless a printable delimiter
    // follows, matching insertText: semantics.
    assert!(!ime.set_marked_text(true));
    let frame = ime.begin_key_down();
    assert_eq!(ime.unmark_text("にほ"), UnmarkTextAction::Commit);
    assert_eq!(ime.state(), ImeState::Committed);
    assert!(!ime.do_command_by_selector(false, true));
    assert!(!ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Ground);

    assert!(!ime.set_marked_text(true));
    let frame = ime.begin_key_down();
    assert_eq!(ime.unmark_text("にほ"), UnmarkTextAction::Commit);
    assert_eq!(ime.insert_text(false, " "), InsertTextAction::None);
    assert!(ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Ground);

    // discard_marked_text resets Preedit to Ground without committing.
    assert!(!ime.set_marked_text(true));
    ime.discard_marked_text();
    assert_eq!(ime.state(), ImeState::Ground);
}

#[allow(unsafe_code)]
pub(super) fn unmark_text_commits_and_preserves_ime_document_on_main(mtm: super::MainThreadMarker) {
    use std::cell::RefCell;
    use std::ptr;
    use std::rc::Rc;

    use rune_objc::app_kit::{NSApplication, NSApplicationActivationPolicy};
    use rune_objc::foundation::{NSAttributedString, NSNotFound};
    use rune_objc::{NSRange, NSString, NSUInteger, msg_send};

    use super::app::RuneApplicationDelegate;
    use super::event_loop::PanicInfo;
    use super::window_delegate::RuneWindowDelegate;
    use crate::event::{Event, Ime, WindowEvent};
    use crate::platform::macos::MacosImeDocument;
    use crate::window::WindowAttributes;

    // SAFETY: `mtm` proves execution on the AppKit main thread.
    let app = unsafe { NSApplication::shared_application() };
    let _ = app.set_activation_policy(NSApplicationActivationPolicy::Accessory);

    let app_delegate =
        RuneApplicationDelegate::new(mtm, None, false, false, false, Rc::new(PanicInfo::default()));
    app_delegate.set_is_running(true);
    // SAFETY: `app_delegate` conforms to `NSApplicationDelegate` and is cleared below.
    unsafe { app.set_delegate(Some(app_delegate.as_any_object())) };

    let mut attrs = WindowAttributes::default();
    attrs.visible = false;
    let window_delegate =
        RuneWindowDelegate::new(&app_delegate, attrs, mtm).expect("create RuneWindowDelegate");
    let view = window_delegate.view();
    let not_found = NSRange::new(NSNotFound as NSUInteger, 0);

    let prefix = || -> Option<String> {
        // SAFETY: `view` is a live `RuneView` implementing `NSTextInputClient` on the main thread.
        unsafe {
            let raw: *mut NSAttributedString = msg_send![
                view.as_any_object(),
                attributedSubstringForProposedRange: NSRange::new(0, 4),
                actualRange: ptr::null_mut::<NSRange>()
            ];
            raw.as_ref().map(|s| s.string().to_string_utf8())
        }
    };
    let set_marked = |text: &str, utf16_len: usize| {
        let ns = NSString::from_str(text);
        // SAFETY: `view` is a live `RuneView` and `ns` stays alive across the message send.
        unsafe {
            let (): () = msg_send![
                view.as_any_object(),
                setMarkedText: ns.as_objc_ptr(),
                selectedRange: NSRange::new(utf16_len, 0),
                replacementRange: not_found
            ];
        }
    };
    let unmark = || {
        // SAFETY: `view` is a live `RuneView` implementing `NSTextInputClient` on the main thread.
        unsafe {
            let (): () = msg_send![view.as_any_object(), unmarkText];
        }
    };
    let doc = || MacosImeDocument {
        text: "some words".into(),
        selection: 10..10,
        start_offset: 0,
    };

    let events: Rc<RefCell<Vec<Ime>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&events);
    app_delegate.set_event_handler(
        move |event, _| {
            if let Event::WindowEvent {
                event: WindowEvent::Ime(ime @ (Ime::Preedit(..) | Ime::Commit(_))),
                ..
            } = event
            {
                sink.borrow_mut().push(ime);
            }
        },
        || {
            view.ime_set_allowed(true);
            view.set_ime_document(Some(doc()));
            assert_eq!(prefix().as_deref(), Some("some"));

            // `unmarkText` commits active marked text after clearing preedit and keeps the document.
            set_marked("にほ", 2);
            unmark();
            assert!(!view.ime_has_marked_text());
            assert_eq!(prefix().as_deref(), Some("some"));
            assert_eq!(
                std::mem::take(&mut *events.borrow_mut()),
                vec![
                    Ime::Preedit("にほ".into(), Some((6, 6))),
                    Ime::Preedit(String::new(), None),
                    Ime::Commit("にほ".into()),
                ],
            );

            // `unmarkText` without marked text does not emit a spurious commit.
            unmark();
            assert_eq!(
                std::mem::take(&mut *events.borrow_mut()),
                vec![Ime::Preedit(String::new(), None)],
            );

            // `discard_marked_text` drops composition without committing and keeps the document.
            set_marked("かな", 2);
            events.borrow_mut().clear();
            let _ = view.discard_marked_text();
            assert!(!view.ime_has_marked_text());
            assert!(
                !events.borrow().iter().any(|e| matches!(e, Ime::Commit(_))),
                "discard_marked_text must not commit discarded text",
            );
            assert_eq!(prefix().as_deref(), Some("some"));

            // Disabling IME still clears the published document.
            view.ime_set_allowed(false);
            assert_eq!(prefix(), None);

            // Discarding marked text before `set_ime_document(None)` clears the document on cancel.
            view.ime_set_allowed(true);
            view.set_ime_document(Some(doc()));
            set_marked("あ", 1);
            let _ = view.discard_marked_text();
            view.set_ime_document(None);
            assert_eq!(prefix(), None);
        },
    );

    drop(view);
    drop(window_delegate);
    // SAFETY: Main thread; detach delegate before dropping it.
    unsafe { app.set_delegate(None) };
}

#[test]
fn unmark_text_commits_and_preserves_ime_document() {
    super::event_loop_tests::run_child_expect(
        "unmark_text_commits_and_preserves_ime_document",
        0,
        true,
    );
}

#[test]
fn intermediate_commit_after_clearing_marked_text_commits_before_new_preedit() {
    let mut ime = MacosIme::default();

    // Active composition -> setMarkedText("") -> insertText("prefix") -> setMarkedText(placeholder)
    // inside a single keyDown: (e.g. vChewing overflow commit).
    assert!(ime.set_marked_text(true));
    let frame = ime.begin_key_down();
    assert!(!ime.set_marked_text(false));
    assert_eq!(ime.state(), ImeState::Ground);
    assert_eq!(ime.insert_text(false, "prefix"), InsertTextAction::CommitDirect);
    assert_eq!(ime.state(), ImeState::Committed);
    assert!(!ime.set_marked_text(true));
    assert_eq!(ime.state(), ImeState::Preedit);
    assert!(!ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Preedit);

    // Multiline intermediate commit after clearing marked text is also accepted.
    let frame = ime.begin_key_down();
    assert!(!ime.set_marked_text(false));
    assert_eq!(ime.insert_text(false, "第一行\n第二行"), InsertTextAction::CommitDirect);
    assert!(!ime.set_marked_text(true));
    assert!(!ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Preedit);

    // Final commit after clearing marked text without reopening preedit commits and suppresses key.
    let frame = ime.begin_key_down();
    assert!(!ime.set_marked_text(false));
    assert_eq!(ime.insert_text(false, "final"), InsertTextAction::CommitDirect);
    assert!(!ime.do_command_by_selector(false, true));
    assert!(!ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Ground);

    // Trailing printable delimiter after a cleared-marked commit still forwards the key.
    assert!(!ime.set_marked_text(true));
    let frame = ime.begin_key_down();
    assert!(!ime.set_marked_text(false));
    assert_eq!(ime.insert_text(false, "final"), InsertTextAction::CommitDirect);
    assert_eq!(ime.insert_text(false, " "), InsertTextAction::None);
    assert!(ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Ground);

    // Empty, bare line-break, and control-only insertions after clearing marked text are rejected.
    for rejected in ["", "\n", "\r\n", "\x1b", "a\0b"] {
        assert!(!ime.set_marked_text(true));
        let frame = ime.begin_key_down();
        assert!(!ime.set_marked_text(false));
        assert_eq!(ime.insert_text(false, rejected), InsertTextAction::None, "{rejected:?}");
        assert!(!ime.finish_key_down(frame, true));
        assert_eq!(ime.state(), ImeState::Ground);
    }

    // Defensive empty setMarkedText: from Ground (no prior Preedit) keeps plain key forwarding.
    let frame = ime.begin_key_down();
    assert!(!ime.set_marked_text(false));
    assert_eq!(ime.insert_text(false, "a"), InsertTextAction::None);
    assert!(ime.finish_key_down(frame, true));
    assert_eq!(ime.state(), ImeState::Ground);

    // Opening and clearing a Preedit in the same keyDown: suppresses raw key forwarding even on
    // the interpretKeyEvents: fallback where handled_by_ime is false.
    let frame = ime.begin_key_down();
    assert!(!ime.set_marked_text(true));
    assert!(!ime.set_marked_text(false));
    assert!(!ime.finish_key_down(frame, false));
    assert_eq!(ime.state(), ImeState::Ground);

    // Nested keyDown: preserves an outer cleared-marked phase across restore.
    assert!(!ime.set_marked_text(true));
    let outer = ime.begin_key_down();
    assert!(!ime.set_marked_text(false));
    let inner = ime.begin_key_down();
    assert!(!ime.finish_key_down(inner, true));
    assert_eq!(ime.insert_text(false, "outer"), InsertTextAction::CommitDirect);
    assert!(!ime.finish_key_down(outer, true));
    assert_eq!(ime.state(), ImeState::Ground);
}

#[allow(unsafe_code)]
pub(super) fn intermediate_commit_preserves_order_on_main(mtm: super::MainThreadMarker) {
    use std::cell::RefCell;
    use std::ops::Range;
    use std::rc::Rc;

    use rune_objc::app_kit::{NSApplication, NSApplicationActivationPolicy};
    use rune_objc::foundation::NSNotFound;
    use rune_objc::{NSRange, NSString, NSUInteger, msg_send};

    use super::app::RuneApplicationDelegate;
    use super::event_loop::PanicInfo;
    use super::hooks::ActiveDirectKeyDown;
    use super::window_delegate::RuneWindowDelegate;
    use crate::event::{Event, Ime, WindowEvent};
    use crate::keyboard::SmolStr;
    use crate::platform::macos::MacosImeDocument;
    use crate::window::WindowAttributes;

    // SAFETY: `mtm` proves execution on the AppKit main thread.
    let app = unsafe { NSApplication::shared_application() };
    let _ = app.set_activation_policy(NSApplicationActivationPolicy::Accessory);

    let app_delegate =
        RuneApplicationDelegate::new(mtm, None, false, false, false, Rc::new(PanicInfo::default()));
    app_delegate.set_is_running(true);
    // SAFETY: `app_delegate` conforms to `NSApplicationDelegate` and is cleared below.
    unsafe { app.set_delegate(Some(app_delegate.as_any_object())) };

    let mut attrs = WindowAttributes::default();
    attrs.visible = false;
    let window_delegate =
        RuneWindowDelegate::new(&app_delegate, attrs, mtm).expect("create RuneWindowDelegate");
    let view = window_delegate.view();
    let not_found = NSRange::new(NSNotFound as NSUInteger, 0);

    let set_marked = |text: &str, utf16_len: usize, rep: NSRange| {
        let ns = NSString::from_str(text);
        // SAFETY: `view` is a live `RuneView` and `ns` stays alive across the message send.
        unsafe {
            let (): () = msg_send![
                view.as_any_object(),
                setMarkedText: ns.as_objc_ptr(),
                selectedRange: NSRange::new(utf16_len, 0),
                replacementRange: rep
            ];
        }
    };
    let insert_text = |text: &str, rep: NSRange| {
        let ns = NSString::from_str(text);
        // SAFETY: `view` is a live `RuneView` and `ns` stays alive across the message send.
        unsafe {
            let (): () = msg_send![
                view.as_any_object(),
                insertText: ns.as_objc_ptr(),
                replacementRange: rep
            ];
        }
    };
    let push_key_down = |chars: &str, defer_dead_key_preedit: bool| {
        let frame = view.with_ime(MacosIme::begin_key_down);
        view.view_state().active_key_down.borrow_mut().push(ActiveDirectKeyDown {
            chars: Some(SmolStr::new(chars)),
            chars_ignoring_mods: Some(SmolStr::new(chars)),
            ctrl: false,
            cmd: false,
            alt: false,
            option_as_alt: false,
            commit: None,
            replacement: None,
            defer_dead_key_preedit,
            deferred_preedit: None,
        });
        frame
    };

    let events: Rc<RefCell<Vec<(Ime, Option<Range<usize>>)>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&events);
    let sink_view = view.clone();
    app_delegate.set_event_handler(
        move |event, _| {
            if let Event::WindowEvent {
                event: WindowEvent::Ime(ime @ (Ime::Preedit(..) | Ime::Commit(_))),
                ..
            } = event
            {
                let non_empty = match &ime {
                    Ime::Preedit(s, _) | Ime::Commit(s) => !s.is_empty(),
                    _ => false,
                };
                let rep = non_empty.then(|| sink_view.take_ime_replacement()).flatten();
                sink.borrow_mut().push((ime, rep));
            }
        },
        || {
            view.ime_set_allowed(true);
            view.set_ime_document(Some(MacosImeDocument {
                text: "some words".into(),
                selection: 10..10,
                start_offset: 0,
            }));

            // (1) Overflow commit inside keyDown:: setMarkedText("") -> insertText(prefix) ->
            // setMarkedText(placeholder) emits Commit strictly before the resumed Preedit.
            set_marked("舊", 1, not_found);
            events.borrow_mut().clear();
            let frame = push_key_down("a", false);
            set_marked("", 0, not_found);
            insert_text("溢位前綴", not_found);
            set_marked(" ", 1, not_found);
            let active = view.view_state().active_key_down.borrow_mut().pop().expect("active keyDown");
            assert_eq!(active.commit, None);
            assert!(!view.with_ime(|ime| ime.finish_key_down(frame, true)));
            assert!(view.ime_has_marked_text());
            assert_eq!(
                std::mem::take(&mut *events.borrow_mut()),
                vec![
                    (Ime::Preedit(String::new(), None), None),
                    (Ime::Commit("溢位前綴".into()), None),
                    (Ime::Preedit(" ".into(), Some((1, 1))), None),
                ],
            );

            // (2) Overflow commit whose text matches the raw key's characters is still emitted.
            let frame = push_key_down("a", false);
            set_marked("", 0, not_found);
            insert_text("a", not_found);
            set_marked(" ", 1, not_found);
            let active = view.view_state().active_key_down.borrow_mut().pop().expect("active keyDown");
            assert_eq!(active.commit, None);
            assert!(!view.with_ime(|ime| ime.finish_key_down(frame, true)));
            assert_eq!(
                std::mem::take(&mut *events.borrow_mut()),
                vec![
                    (Ime::Preedit(String::new(), None), None),
                    (Ime::Commit("a".into()), None),
                    (Ime::Preedit(" ".into(), Some((1, 1))), None),
                ],
            );

            // (3) Buffered direct commit from Ground before setMarkedText: flushes with its own
            // replacement range ahead of the new Preedit and cancels Option dead-key deferral.
            set_marked("", 0, not_found);
            events.borrow_mut().clear();
            let frame = push_key_down(",", true);
            insert_text("，", NSRange::new(5, 5));
            set_marked("注", 1, not_found);
            let active = view.view_state().active_key_down.borrow_mut().pop().expect("active keyDown");
            assert_eq!(active.commit, None);
            assert_eq!(active.deferred_preedit, None);
            assert!(!view.with_ime(|ime| ime.finish_key_down(frame, true)));
            assert_eq!(
                std::mem::take(&mut *events.borrow_mut()),
                vec![
                    (Ime::Commit("，".into()), Some(5..10)),
                    (Ime::Preedit("注".into(), Some((3, 3))), None),
                ],
            );
        },
    );

    drop(view);
    drop(window_delegate);
    // SAFETY: Main thread; detach delegate before dropping it.
    unsafe { app.set_delegate(None) };
}

#[test]
fn intermediate_commit_preserves_order() {
    super::event_loop_tests::run_child_expect("intermediate_commit_preserves_order", 0, true);
}
