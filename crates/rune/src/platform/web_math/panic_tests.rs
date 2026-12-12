use std::any::Any;
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, Location, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;

use crate::platform::web_math::islands::{SharedIslandDefaults, SharedIslandRuntime};
use crate::{App, AppSpec, Env, PanicPhase, el};

use super::{
    NON_STRING_PANIC_MESSAGE, PANIC_DOM_ATTR, PANIC_DOM_ATTR_VALUE, PANIC_EVENT_NAME,
    PanicEnterStatus, PanicGate, WebPanicInfo,
};

#[test]
fn extract_payload_handles_str_string_empty_and_non_string() {
    let static_msg: &(dyn Any + Send) = &"canvas exploded";
    assert_eq!(WebPanicInfo::extract_payload(static_msg), "canvas exploded");

    let owned_msg: &(dyn Any + Send) = &String::from("formatted panic 42");
    assert_eq!(WebPanicInfo::extract_payload(owned_msg), "formatted panic 42");

    let empty_msg: &(dyn Any + Send) = &"";
    assert_eq!(WebPanicInfo::extract_payload(empty_msg), "");

    struct CustomPayload(u32);
    let payload = CustomPayload(7);
    assert_eq!(payload.0, 7);
    let custom: &(dyn Any + Send) = &payload;
    assert_eq!(WebPanicInfo::extract_payload(custom), NON_STRING_PANIC_MESSAGE);

    let int_payload: &(dyn Any + Send) = &123usize;
    assert_eq!(WebPanicInfo::extract_payload(int_payload), NON_STRING_PANIC_MESSAGE);
}

#[test]
fn location_extraction_formats_file_line_column_and_handles_missing() {
    assert_eq!(
        WebPanicInfo::format_location("src/view.rs", 42, 9).as_deref(),
        Some("src/view.rs:42:9"),
    );
    assert_eq!(WebPanicInfo::format_location("", 10, 1), None);
    assert_eq!(WebPanicInfo::extract_location(None), None);

    let caller = Location::caller();
    let expected = format!("{}:{}:{}", caller.file(), caller.line(), caller.column());
    assert_eq!(WebPanicInfo::extract_location(Some(caller)), Some(expected));
}

#[test]
fn web_panic_info_formats_console_message_and_builds_panic_report() {
    let with_loc = WebPanicInfo {
        message: "index out of bounds".into(),
        location: Some("src/main.rs:88:13".into()),
        phase: PanicPhase::View,
    };
    assert_eq!(
        with_loc.console_message(),
        "rune panicked (view) at src/main.rs:88:13: index out of bounds",
    );

    let report = with_loc.into_report(12.5);
    assert_eq!(report.phase(), PanicPhase::View);
    assert_eq!(report.message(), "index out of bounds");
    assert_eq!(report.count(), 1);
    assert!(!report.is_repeat());
    assert_eq!(report.clock(), 12.5);
    assert_eq!(report.location(), Some("src/main.rs:88:13"));
    assert_eq!(report.context(), None);
    assert_eq!(report.details(), "[view] index out of bounds at src/main.rs:88:13");

    let with_loc_empty = WebPanicInfo {
        message: String::new(),
        location: Some("src/main.rs:12:5".into()),
        phase: PanicPhase::Handler,
    };
    assert_eq!(with_loc_empty.console_message(), "rune panicked (handler) at src/main.rs:12:5");

    let no_loc = WebPanicInfo {
        message: "boom".into(),
        location: None,
        phase: PanicPhase::Update,
    };
    assert_eq!(no_loc.console_message(), "rune panicked (update): boom");

    let no_loc_empty = WebPanicInfo {
        message: String::new(),
        location: None,
        phase: PanicPhase::Poll,
    };
    assert_eq!(no_loc_empty.console_message(), "rune panicked (poll)");
}

#[test]
fn web_panic_info_from_parts_combines_payload_location_and_phase() {
    let payload: &(dyn Any + Send) = &String::from("bad state");
    let loc = Location::caller();
    let info = WebPanicInfo::from_parts(payload, Some(loc), PanicPhase::Handler);
    assert_eq!(info.message, "bad state");
    assert_eq!(
        info.location,
        Some(format!("{}:{}:{}", loc.file(), loc.line(), loc.column())),
    );
    assert_eq!(info.phase, PanicPhase::Handler);
    assert_eq!(PANIC_EVENT_NAME, "runepanic");
    assert_eq!(PANIC_DOM_ATTR, "data-rune-panicked");
    assert_eq!(PANIC_DOM_ATTR_VALUE, "true");
}

#[test]
fn panic_gate_blocks_reentrancy_and_latches_panicked_state() {
    let gate = PanicGate::new();
    assert!(!gate.is_panicked());
    assert!(!gate.in_hook());

    {
        let first = gate.try_enter().expect("first panic enters hook");
        assert!(first.is_first());
        assert!(gate.is_panicked());
        assert!(gate.in_hook());

        // A nested panic triggered while inside the hook must not recurse.
        assert!(gate.try_enter().is_none(), "re-entrant entry must be blocked");
        assert_eq!(gate.enter_status(), PanicEnterStatus::Reentrant);
        assert!(gate.in_hook(), "blocked re-entrant check must not clear in_hook");
        assert!(gate.is_panicked());
    }

    assert!(!gate.in_hook(), "dropping guard clears in_hook");
    assert!(gate.is_panicked(), "panicked stays latched permanently");

    // A later non-reentrant panic enters as Subsequent (skipping duplicate DOM/on_panic dispatch)
    // while still blocking any nested re-entrancy of its own.
    {
        let second = gate.try_enter().expect("subsequent panic enters as non-first");
        assert!(!second.is_first());
        assert!(gate.in_hook());
        assert!(gate.try_enter().is_none(), "nested re-entrancy stays blocked");
    }
    assert!(!gate.in_hook());
    assert!(gate.is_panicked());
}

#[test]
fn panic_gate_releases_in_hook_when_guarded_body_unwinds() {
    let gate = PanicGate::new();
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        let guard = gate.try_enter().expect("first entry");
        assert!(guard.is_first());
        assert!(gate.in_hook());
        panic!("hook body panicked");
    }));
    assert!(unwound.is_err());
    assert!(!gate.in_hook(), "Drop guard must clear in_hook even on unwind");
    assert!(gate.is_panicked(), "panicked latch stays set after unwind");
}

#[test]
fn shared_island_try_invoke_on_panic_runs_when_unborrowed_and_skips_when_borrowed() {
    #[derive(Default)]
    struct State {
        seen: Vec<String>,
    }

    let seen_log = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen_clone = Rc::clone(&seen_log);
    let spec = AppSpec::new("WebPanic", (320.0, 200.0), State::default, |_, _| el());
    let app = App::new(spec).on_panic(move |state: &mut State, report, _tx| {
        state.seen.push(report.details());
        seen_clone.borrow_mut().push(report.details());
    });
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (320.0, 200.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake,
    );
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false,
        cpu_first: crate::CpuFirst::Auto,
    };
    let mut island = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );

    let report = WebPanicInfo {
        message: "boom".into(),
        location: Some("src/app.rs:10:5".into()),
        phase: PanicPhase::View,
    }
    .into_report(1.0);

    // When state is already borrowed on the stack (e.g. panic inside `view`), try_invoke_on_panic
    // returns false cleanly instead of triggering a nested BorrowMutError panic.
    {
        let shared_state = Rc::clone(&island.state);
        let _active_borrow = shared_state.borrow();
        assert!(!island.try_invoke_on_panic(&report));
    }
    assert!(seen_log.borrow().is_empty());

    // When state is not borrowed, try_invoke_on_panic invokes App::on_panic with &mut S.
    assert!(island.try_invoke_on_panic(&report));
    assert_eq!(seen_log.borrow().as_slice(), &["[view] boom at src/app.rs:10:5"]);
    assert_eq!(island.state.borrow().seen.as_slice(), &["[view] boom at src/app.rs:10:5"]);

    // Without on_panic registered, try_invoke_on_panic returns false cleanly.
    let plain_spec = AppSpec::new("Plain", (320.0, 200.0), State::default, |_, _| el());
    let plain_app = App::new(plain_spec);
    let plain_wake: crate::Waker = Arc::new(|| {});
    let (plain_rt, plain_shared, _, _, plain_fonts) = crate::platform::web_math::start_web_runtime(
        plain_app,
        (320.0, 200.0),
        Env::new(false, 1.0),
        plain_wake.clone(),
        plain_wake,
    );
    let plain_defaults = SharedIslandDefaults {
        fonts: plain_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false,
        cpu_first: crate::CpuFirst::Auto,
    };
    let mut plain_island = SharedIslandRuntime::from_primary(
        plain_rt,
        plain_shared,
        plain_defaults,
        #[cfg(debug_assertions)]
        None,
    );
    assert!(!plain_island.try_invoke_on_panic(&report));
}
