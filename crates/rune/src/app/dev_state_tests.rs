use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use super::*;
use crate::{App, AppSpec, Cx, Env, el};

#[test]
fn storage_key_is_deterministic_and_scoped_by_app_canvas_and_path() {
    let a = storage_key("Notes", None, "/");
    let a_again = storage_key("Notes", None, "/");
    assert_eq!(a, a_again);
    assert!(a.starts_with(STORAGE_KEY_PREFIX));
    assert_eq!(a.len(), STORAGE_KEY_PREFIX.len() + 32);

    let different_title = storage_key("Other", None, "/");
    let different_path = storage_key("Notes", None, "/sub/");
    let empty_canvas = storage_key("Notes", Some(""), "/");
    let named_canvas = storage_key("Notes", Some("editor"), "/");

    assert_ne!(a, different_title);
    assert_ne!(a, different_path);
    assert_ne!(a, empty_canvas);
    assert_ne!(empty_canvas, named_canvas);
    assert_ne!(a, named_canvas);
}

#[test]
fn encode_and_decode_round_trip_and_enforce_size_cap() {
    let cases: Vec<Vec<u8>> = vec![
        vec![],
        vec![0],
        vec![1, 2],
        vec![1, 2, 3],
        vec![1, 2, 3, 4],
        (0u8..=255u8).collect(),
        b"selected=42;draft=hello world!".to_vec(),
    ];
    for raw in cases {
        let encoded = encode_payload(&raw).expect("small payload encodes");
        assert!(encoded.len() <= MAX_ENCODED_BYTES);
        let decoded = decode_payload(&encoded).expect("encoded payload decodes");
        assert_eq!(decoded, raw);
    }

    let exact_limit = vec![0xA5; MAX_RAW_BYTES];
    let encoded = encode_payload(&exact_limit).expect("exact cap encodes");
    assert_eq!(encoded.len(), MAX_ENCODED_BYTES);
    assert_eq!(decode_payload(&encoded).as_deref(), Some(exact_limit.as_slice()));

    let over_limit = vec![0xA5; MAX_RAW_BYTES + 1];
    assert!(encode_payload(&over_limit).is_none(), "oversized raw payload must be skipped");

    let over_encoded = "A".repeat(MAX_ENCODED_BYTES + 4);
    assert!(decode_payload(&over_encoded).is_none(), "oversized base64 string must be rejected");
}

#[test]
fn decode_payload_rejects_malformed_inputs_safely() {
    let bad = [
        "A",
        "AA",
        "AAA",
        "AAAAA",
        "====",
        "A===",
        "AA=A",
        "AA==AAAA",
        "AB==",   // non-zero trailing 4 bits
        "AAB=",   // non-zero trailing 2 bits
        "AA!A",   // invalid symbol
        "AA A",   // whitespace
        "AA-_",   // url-safe alphabet not accepted
        "éééé",   // non-ASCII
    ];
    for sample in bad {
        assert!(decode_payload(sample).is_none(), "malformed base64 {sample:?} must return None");
    }
}

#[cfg(debug_assertions)]
#[test]
fn web_startup_runs_restore_after_init_and_before_setup_and_first_view() {
    #[derive(Default)]
    struct State {
        order: Rc<RefCell<Vec<&'static str>>>,
        page: u32,
        draft: String,
    }

    let order = Rc::new(RefCell::new(Vec::new()));
    let init_order = Rc::clone(&order);
    let restore_order = Rc::clone(&order);

    let mut spec = AppSpec::new(
        "DevStateOrder",
        (320.0, 200.0),
        State::default,
        |s: &State, _cx: &mut Cx<State>| {
            s.order.borrow_mut().push("view");
            assert_eq!(s.page, 3, "first view must observe restored page");
            assert_eq!(s.draft, "hello", "first view must observe restored draft");
            el()
        },
    );
    spec.setup = Some(|s: &mut State, _wake| {
        s.order.borrow_mut().push("setup");
        assert_eq!(s.page, 3, "setup must observe restored page");
        assert_eq!(s.draft, "hello", "setup must observe restored draft");
    });

    let app = App::new(spec)
        .init(move || {
            init_order.borrow_mut().push("init");
            State {
                order: Rc::clone(&init_order),
                page: 0,
                draft: String::new(),
            }
        })
        .dev_state(
            |s| format!("{}:{}", s.page, s.draft).into_bytes(),
            move |s, bytes| {
                restore_order.borrow_mut().push("restore");
                if let Ok(text) = String::from_utf8(bytes)
                    && let Some((page, draft)) = text.split_once(':')
                {
                    s.page = page.parse().unwrap_or(0);
                    s.draft = draft.to_owned();
                }
            },
        );

    let encoded = encode_payload(b"3:hello").unwrap();
    let decoded = decode_payload(&encoded);

    let wake: crate::Waker = Arc::new(|| {});
    let ((mut rt, _, _, _, _), dev_state) = crate::platform::web_math::start_web_runtime_with_dev_state(
        app,
        (320.0, 200.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake,
        decoded,
    );

    assert_eq!(*order.borrow(), vec!["init", "restore", "setup"]);

    // First view runs on the restored state.
    rt.frame(0.0);
    assert_eq!(*order.borrow(), vec!["init", "restore", "setup", "view"]);

    // Subsequent save captures the updated state cleanly.
    rt.state.page = 7;
    rt.state.draft = "updated".into();
    let saved = dev_state.expect("dev_state retained").save(&rt.state);
    assert_eq!(saved, b"7:updated");
}

#[cfg(debug_assertions)]
#[test]
fn restore_receives_owned_bytes_for_async_hydration_and_skips_when_absent() {
    #[derive(Default)]
    struct AsyncState {
        pending_restore: Option<Vec<u8>>,
        restore_calls: usize,
        selected_id: Option<String>,
    }

    let make_app = || {
        let spec = AppSpec::new("AsyncApp", (320.0, 200.0), AsyncState::default, |_, _| el());
        App::new(spec).dev_state(
            |s| s.selected_id.clone().unwrap_or_default().into_bytes(),
            |s, bytes| {
                s.restore_calls += 1;
                s.pending_restore = Some(bytes);
            },
        )
    };

    let wake: crate::Waker = Arc::new(|| {});

    // When no snapshot exists (or malformed data decoded to None), restore is not called.
    let ((rt_fresh, _, _, _, _), _) = crate::platform::web_math::start_web_runtime_with_dev_state(
        make_app(),
        (320.0, 200.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake.clone(),
        decode_payload("not!valid!base64"),
    );
    assert_eq!(rt_fresh.state.restore_calls, 0);
    assert!(rt_fresh.state.pending_restore.is_none());

    // When snapshot bytes exist, restore can stash the owned Vec<u8> for later async hydration.
    let ((mut rt_restored, _, _, _, _), dev_state) =
        crate::platform::web_math::start_web_runtime_with_dev_state(
            make_app(),
            (320.0, 200.0),
            Env::new(false, 1.0),
            wake.clone(),
            wake,
            Some(b"item-99".to_vec()),
        );
    assert_eq!(rt_restored.state.restore_calls, 1);
    assert_eq!(rt_restored.state.pending_restore.as_deref(), Some(&b"item-99"[..]));

    // Simulate async data arrival consuming the stashed bytes.
    if let Some(bytes) = rt_restored.state.pending_restore.take() {
        rt_restored.state.selected_id = String::from_utf8(bytes).ok();
    }
    assert_eq!(rt_restored.state.selected_id.as_deref(), Some("item-99"));
    assert_eq!(dev_state.unwrap().save(&rt_restored.state), b"item-99");
}

#[test]
fn web_build_reload_script_invokes_dev_save_before_reloading() {
    let script = include_str!("../../../../scripts/web-build.sh");
    let start = script
        .find("cat > \"$out/reload.js\"")
        .expect("scripts/web-build.sh must emit reload.js");
    let rest = &script[start..];
    let end = rest.find("\nJS\n").or_else(|| rest.find("\r\nJS\r\n")).expect("end of reload.js heredoc");
    let reload_js = &rest[..end];

    let save_pos = reload_js
        .find("__runeDevSave")
        .expect("reload.js must call window.__runeDevSave");
    let reload_pos = reload_js
        .find("location.reload()")
        .expect("reload.js must call location.reload()");
    assert!(
        save_pos < reload_pos,
        "reload.js must invoke window.__runeDevSave before location.reload()"
    );
}

#[test]
fn desktop_bundle_round_trips_and_enforces_integrity_and_size_cap() {
    let entries: Vec<(&str, &[u8])> = vec![
        ("main", b"page=2;draft=hello"),
        ("empty", b""),
        ("inspector", &[0, 1, 2, 255]),
    ];
    let encoded = encode_desktop_bundle(&entries).expect("valid bundle encodes");
    let decoded = decode_desktop_bundle(&encoded).expect("valid bundle decodes");
    assert_eq!(
        decoded,
        vec![
            ("main".to_owned(), b"page=2;draft=hello".to_vec()),
            ("empty".to_owned(), Vec::new()),
            ("inspector".to_owned(), vec![0, 1, 2, 255]),
        ]
    );

    // Exact 3 MiB raw payload succeeds.
    let exact = vec![0xA5u8; MAX_RAW_BYTES];
    let encoded_exact = encode_desktop_bundle(&[("main", &exact)]).expect("exact cap encodes");
    assert!(encoded_exact.len() <= DESKTOP_MAX_FILE_BYTES);
    let decoded_exact = decode_desktop_bundle(&encoded_exact).expect("exact cap decodes");
    assert_eq!(decoded_exact.len(), 1);
    assert_eq!(decoded_exact[0].1.len(), MAX_RAW_BYTES);

    // 1 byte over 3 MiB raw payload is rejected.
    let over = vec![0xA5u8; MAX_RAW_BYTES + 1];
    assert!(encode_desktop_bundle(&[("main", &over)]).is_none());

    // Empty entries list or empty key is rejected.
    assert!(encode_desktop_bundle(&[]).is_none());
    assert!(encode_desktop_bundle(&[("", b"x")]).is_none());

    // Tampered payload, bad magic, or trailing bytes fail decoding.
    let mut bad_magic = encoded.clone();
    bad_magic[0] ^= 0x01;
    assert!(decode_desktop_bundle(&bad_magic).is_none());

    let mut bad_hash = encoded.clone();
    let last = bad_hash.len() - 1;
    bad_hash[last] ^= 0x80;
    assert!(decode_desktop_bundle(&bad_hash).is_none());

    let mut with_trailing = encoded;
    with_trailing.push(0);
    assert!(decode_desktop_bundle(&with_trailing).is_none());
}

#[test]
fn rune_dev_script_sets_dev_state_env_and_requests_save_before_stopping() {
    let script = include_str!("../../../../scripts/rune-dev");
    assert!(
        script.contains(STATE_FILE_ENV),
        "scripts/rune-dev must export {STATE_FILE_ENV}"
    );
    assert!(
        script.contains(STATE_CONTROL_ENV),
        "scripts/rune-dev must export {STATE_CONTROL_ENV}"
    );
    let save_pos = script
        .find("handoff.request_save()")
        .expect("scripts/rune-dev must call handoff.request_save() before stopping on restart");
    let stop_pos = script[save_pos..]
        .find("stop(process)")
        .expect("scripts/rune-dev must call stop(process) after handoff.request_save()");
    assert!(stop_pos > 0);
}
