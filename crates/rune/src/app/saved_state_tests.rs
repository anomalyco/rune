use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::runtime::Node;
use crate::{App, AppSpec, Cx, El, Env, WindowSpec, el};

#[test]
fn saved_state_wrapper_enforces_256_kib_cap_and_empty_checks() {
    assert_eq!(MAX_SAVED_STATE_BYTES, 256 * 1024);
    assert_eq!(SavedState::MAX_BYTES, MAX_SAVED_STATE_BYTES);

    let empty = SavedState::new(Vec::new()).expect("empty payload fits");
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.as_bytes(), b"");

    let exact = SavedState::new(vec![0x5A; MAX_SAVED_STATE_BYTES]).expect("exact 256 KiB fits");
    assert_eq!(exact.len(), MAX_SAVED_STATE_BYTES);
    assert!(!exact.is_empty());
    assert_eq!(exact.into_bytes().len(), MAX_SAVED_STATE_BYTES);

    let oversized = SavedState::new(vec![0x5A; MAX_SAVED_STATE_BYTES + 1]);
    assert!(oversized.is_none(), "payload > 256 KiB must be rejected cleanly");
}

#[test]
fn bundle_encode_decode_round_trips_stack_and_entries_and_enforces_cap() {
    let encoded = encode_bundle(
        &["main", "settings", "detail"],
        &[("main", b"tab=2"), ("settings", b"dark=1")],
    )
    .expect("valid bundle encodes");
    assert!(encoded.starts_with(&ENVELOPE_MAGIC));
    assert!(encoded.len() <= MAX_SAVED_STATE_BYTES);

    let decoded = decode_bundle(&encoded).expect("valid bundle decodes");
    assert!(!decoded.raw_root);
    assert_eq!(decoded.visible_stack, vec!["main", "settings", "detail"]);
    assert_eq!(
        decoded.entries,
        vec![
            ("main".to_owned(), b"tab=2".to_vec()),
            ("settings".to_owned(), b"dark=1".to_vec()),
        ],
    );

    // Raw non-envelope payload falls back cleanly to raw root entry.
    let raw = decode_bundle(b"draft=hello").expect("raw bytes decode for root");
    assert!(raw.raw_root);
    assert!(raw.visible_stack.is_empty());
    assert_eq!(raw.root_bytes(), Some(b"draft=hello".as_slice()));

    // Empty state is a clean no-op.
    assert_eq!(encode_bundle(&["main"], &[]), Err(BundleEncodeError::Empty));
    assert_eq!(encode_bundle(&[], &[]), Err(BundleEncodeError::Empty));
    assert!(decode_bundle(&[]).is_none());

    // Exact cap fits, 1 byte over cap is rejected without panic.
    let framing_overhead = ENVELOPE_HEADER_LEN + 8 + (4 + 4) + (4 + 4 + 4);
    let max_payload = vec![0xAB; MAX_SAVED_STATE_BYTES - framing_overhead];
    let at_cap = encode_bundle(&["main"], &[("main", &max_payload)]).expect("exact cap encodes");
    assert_eq!(at_cap.len(), MAX_SAVED_STATE_BYTES);
    assert_eq!(
        decode_bundle(&at_cap).and_then(|b| b.root_bytes().map(ToOwned::to_owned)),
        Some(max_payload),
    );

    let over_payload = vec![0xAB; MAX_SAVED_STATE_BYTES - framing_overhead + 1];
    assert_eq!(
        encode_bundle(&["main"], &[("main", &over_payload)]),
        Err(BundleEncodeError::Oversized {
            actual: MAX_SAVED_STATE_BYTES + 1,
            max: MAX_SAVED_STATE_BYTES,
        }),
    );
    assert!(decode_bundle(&vec![0xCD; MAX_SAVED_STATE_BYTES + 1]).is_none());
}

#[test]
fn decode_bundle_rejects_corrupt_truncated_and_tampered_envelopes() {
    let encoded = encode_bundle(&["main", "prefs"], &[("main", b"ok")]).expect("encodes");

    // Truncated header or body.
    assert!(decode_bundle(&encoded[..ENVELOPE_MAGIC.len()]).is_none());
    assert!(decode_bundle(&encoded[..ENVELOPE_HEADER_LEN - 1]).is_none());
    assert!(decode_bundle(&encoded[..encoded.len() - 1]).is_none());

    // Tampered body byte fails BLAKE3 check.
    let mut tampered = encoded.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    assert!(decode_bundle(&tampered).is_none());

    // Trailing garbage fails length check.
    let mut extended = encoded;
    extended.push(0);
    assert!(decode_bundle(&extended).is_none());
}

#[test]
fn headless_save_and_cold_restart_restore_runs_after_init_and_before_setup_and_first_view() {
    clear_pending();

    #[derive(Default)]
    struct NotesState {
        order: Rc<RefCell<Vec<&'static str>>>,
        tab: u8,
        draft: String,
    }

    // 1. First session: mutate state and serialize via `on_save_state`.
    let spec1 = AppSpec::new("Notes", (360.0, 640.0), NotesState::default, |_, _| el());
    let mut first = App::new(spec1)
        .on_save_state(|s| format!("{}:{}", s.tab, s.draft).into_bytes())
        .into_saved_state_runtime((360.0, 640.0), Env::new(false, 1.0));
    first.state_mut().tab = 3;
    first.state_mut().draft = "process-death draft".to_owned();
    let saved_bytes = first.save_state().expect("save_state produces bytes");
    assert_eq!(saved_bytes, b"3:process-death draft");
    drop(first);

    // 2. Cold restart: deliver saved bytes via `with_saved_state`, verify direct read and
    //    callback ordering (`init` -> `restore` -> `setup` -> first `view`).
    let order = Rc::new(RefCell::new(Vec::new()));
    let init_order = Rc::clone(&order);
    let restore_order = Rc::clone(&order);

    let mut spec2 = AppSpec::new(
        "Notes",
        (360.0, 640.0),
        NotesState::default,
        |s: &NotesState, _cx: &mut Cx<NotesState>| {
            s.order.borrow_mut().push("view");
            assert_eq!(s.tab, 3, "first view must observe restored tab");
            assert_eq!(s.draft, "process-death draft", "first view must observe restored draft");
            el()
        },
    );
    spec2.setup = Some(|s: &mut NotesState, _wake| {
        s.order.borrow_mut().push("setup");
        assert_eq!(s.tab, 3, "setup must observe restored tab");
        assert_eq!(s.draft, "process-death draft", "setup must observe restored draft");
    });

    let app = App::new(spec2)
        .init(move || {
            init_order.borrow_mut().push("init");
            NotesState {
                order: Rc::clone(&init_order),
                tab: 0,
                draft: String::new(),
            }
        })
        .with_saved_state(saved_bytes.clone())
        .saved_state(
            |s| format!("{}:{}", s.tab, s.draft).into_bytes(),
            move |s, bytes| {
                restore_order.borrow_mut().push("restore");
                let text = std::str::from_utf8(bytes).expect("valid utf8");
                let (tab, draft) = text.split_once(':').expect("delimited");
                s.tab = tab.parse().expect("tab int");
                s.draft = draft.to_owned();
            },
        );
    assert_eq!(
        app.initial_saved_state(),
        Some(saved_bytes.as_slice()),
        "initial_saved_state must expose direct read before startup",
    );

    let mut restored = app.into_saved_state_runtime((360.0, 640.0), Env::new(false, 1.0));
    let animating = restored.runtime_mut().frame(0.0);
    drop(animating);
    assert_eq!(*order.borrow(), vec!["init", "restore", "setup", "view"]);
    assert_eq!(restored.save_state(), Some(saved_bytes));
}

#[test]
fn pre_handler_buffering_and_window_spec_key_isolation_deliver_without_dropping() {
    clear_pending();

    // Stage a multi-window bundle BEFORE `App` or `WindowSpec` exist (simulating Android
    // `onCreate` calling `nativeRestoreState` before `nativeInit` / `APP_ENTRY`).
    let bundle_bytes = encode_bundle(
        &["main", "prefs"],
        &[("main", b"main-payload"), ("prefs", b"prefs-payload")],
    )
    .expect("bundle encodes");
    assert!(stage_pending_bytes(Some(&bundle_bytes)));

    // Direct read on root `App` sees `"main"`, secondary `WindowSpec` sees `"prefs"`, and an
    // unrelated `WindowSpec` sees `None` (never misrouted `"main"` bytes).
    let main_app = App::new(AppSpec::new("Main", (320.0, 480.0), String::new, |_, _| el()));
    assert_eq!(main_app.initial_saved_state(), Some(b"main-payload".as_slice()));

    let prefs_spec = WindowSpec::new(
        "prefs",
        AppSpec::new("Prefs", (320.0, 480.0), String::new, |_, _| el()),
    );
    assert_eq!(prefs_spec.initial_saved_state(), Some(b"prefs-payload".as_slice()));

    let other_spec = WindowSpec::new(
        "other",
        AppSpec::new("Other", (320.0, 480.0), String::new, |_, _| el()),
    );
    assert_eq!(other_spec.initial_saved_state(), None);

    // Pre-handler buffering on a live `SavedStateRuntime`: bytes arrive before `on_restore_state`
    // is registered and are flushed immediately once `set_on_restore_state` is called.
    let mut rt = main_app.into_saved_state_runtime((320.0, 480.0), Env::new(false, 1.0));
    assert!(rt.state().is_empty(), "no restore handler yet");
    assert!(
        rt.set_on_restore_state(|s, bytes| {
            *s = String::from_utf8(bytes.to_vec()).expect("utf8");
        }),
        "registering restore handler must flush buffered bytes",
    );
    assert_eq!(rt.state(), "main-payload");

    // Late delivery on an already-live runtime updates state immediately.
    assert!(rt.restore_saved_state(b"late-update"));
    assert_eq!(rt.state(), "late-update");
    clear_pending();
}

#[test]
fn oversized_and_empty_payloads_are_clean_no_ops_without_panicking() {
    clear_pending();
    let restore_calls = Rc::new(RefCell::new(0usize));
    let calls_cb = Rc::clone(&restore_calls);

    let app = App::new(AppSpec::new("Guard", (320.0, 480.0), || false, |_, _| el()))
        .with_saved_state(vec![0xEE; MAX_SAVED_STATE_BYTES + 1])
        .on_save_state(|oversized| {
            if *oversized {
                vec![0xFF; MAX_SAVED_STATE_BYTES + 1]
            } else {
                Vec::new()
            }
        })
        .on_restore_state(move |_, _| {
            *calls_cb.borrow_mut() += 1;
        });
    assert_eq!(app.initial_saved_state(), None, "oversized with_saved_state must be rejected");

    let mut rt = app.into_saved_state_runtime((320.0, 480.0), Env::new(false, 1.0));
    assert_eq!(*restore_calls.borrow(), 0, "rejected payload must not invoke restore");

    // Empty save -> None.
    assert_eq!(rt.save_state(), None);

    // Oversized save -> None without panic.
    *rt.state_mut() = true;
    assert_eq!(rt.save_state(), None);

    // Empty and oversized late restores -> false without invoking callback.
    assert!(!rt.restore_saved_state(&[]));
    assert!(!rt.restore_saved_state(&vec![0xAA; MAX_SAVED_STATE_BYTES + 1]));
    assert_eq!(*restore_calls.borrow(), 0);

    // Oversized staging -> rejected and clears pending buffer.
    assert!(!stage_pending_bytes(Some(&vec![0xBB; MAX_SAVED_STATE_BYTES + 1])));
    assert!(take_pending_bundle().is_none());
}

#[test]
fn saved_state_preserves_el_and_node_size_invariants() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain strictly 144 bytes");
    }
    assert!(std::mem::size_of::<El>() <= 160);
    assert!(std::mem::size_of::<Node>() <= 144);
}