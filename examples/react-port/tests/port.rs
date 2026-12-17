//! Testing Library-style headless integration tests for `examples/react-port`.
//!
//! Drives the app through `App::headless_runtime_with_on_ready` and asserts on the accessibility
//! accessibility JSON (`Runtime::accessibility_json`) rather than internal view structs.

#![forbid(unsafe_code)]

use std::time::Duration;

use react_port::{LoadState, State, app_with_delay};
use rune::memo::MemoVerifyMode;
use rune::{Env, Key, KeyEvent, Runtime};
use rune::rune_json::Value;

const DT: f64 = 1.0 / 60.0;
const SIZE: (f32, f32) = (920.0, 620.0);

fn find_node<'a>(node: &'a Value, pred: &impl Fn(&Value) -> bool) -> Option<&'a Value> {
    if pred(node) {
        return Some(node);
    }
    node.get("children")?
        .as_array()?
        .iter()
        .find_map(|child| find_node(child, pred))
}

fn by_key<'a>(tree: &'a Value, key: &str) -> Option<&'a Value> {
    find_node(tree, &|n| n.get("key").and_then(Value::as_str) == Some(key))
}

fn has_state(node: &Value, state: &str) -> bool {
    node.get("states")
        .and_then(Value::as_array)
        .is_some_and(|states| states.iter().any(|s| s.as_str() == Some(state)))
}

fn wait_until_loaded(rt: &mut Runtime<State>) {
    for _ in 0..200 {
        if matches!(rt.state.load, LoadState::Ready(_)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
        rt.frame(DT);
    }
    panic!("inbox did not finish loading in time");
}

fn type_text(rt: &mut Runtime<State>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent::from(Key::Text(ch.to_string())));
        rt.frame(DT);
    }
}

#[test]
fn inbox_load_filter_navigate_delete_and_modal_flow() {
    let mut rt = app_with_delay(Duration::ZERO)
        .headless_runtime_with_on_ready(SIZE, Env::new(true, 1.0));
    rt.verify_memos(MemoVerifyMode::STRICT);

    // Frame 0 renders the loading status before `on_ready` kicks off the background fetch.
    rt.frame(0.0);
    let initial = rt.accessibility_json();
    assert!(by_key(&initial, "loading").is_some(), "expected loading indicator on frame 0");

    // Step frames until `Latest` delivers the seeded rows through `poll`.
    rt.frame(DT);
    wait_until_loaded(&mut rt);

    let loaded = rt.accessibility_json();
    assert!(by_key(&loaded, "item-1").is_some());
    assert!(by_key(&loaded, "item-4").is_some());

    // Icon button carries an accessible name and a hover tooltip.
    let reload = by_key(&loaded, "reload").expect("reload button");
    assert_eq!(reload.get("name").and_then(Value::as_str), Some("Reload inbox"));
    assert!(
        rt.help_regions().iter().any(|(_, tip)| tip == "Reload inbox"),
        "expected tooltip text for reload icon button"
    );

    // Filter via controlled `TextEdit` input.
    rt.click("filter");
    type_text(&mut rt, "audit");
    let filtered = rt.accessibility_json();
    assert!(by_key(&filtered, "item-3").is_some(), "matching row should remain");
    assert!(by_key(&filtered, "item-1").is_none(), "non-matching row should be filtered out");

    // Clear filter and verify full list returns.
    rt.click("clear-filter");
    let cleared = rt.accessibility_json();
    assert!(by_key(&cleared, "item-1").is_some());
    assert!(by_key(&cleared, "item-2").is_some());

    // Arrow-key navigation inside the `listbox` focus group selects and focuses the next row.
    rt.update(|_, tx| tx.focus("item-1", true));
    rt.frame(DT);
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(DT);
    let after_down = rt.accessibility_json();
    let row2 = by_key(&after_down, "item-2").expect("item-2 row");
    assert!(has_state(row2, "focused"), "Down arrow should focus item-2");
    assert!(has_state(row2, "selected"), "focus_follows should select item-2");

    // Deleting item 2 moves selection and keyboard focus to the next remaining row (item 3).
    rt.click("delete-item");
    let after_delete = rt.accessibility_json();
    assert!(by_key(&after_delete, "item-2").is_none(), "deleted row should disappear");
    let row3 = by_key(&after_delete, "item-3").expect("item-3 row");
    assert!(has_state(row3, "focused"), "delete should move focus to next row");
    assert!(has_state(row3, "selected"), "delete should select next row");

    // Open the "New item" modal and submit an empty form.
    rt.click("new-item");
    let modal_open = rt.accessibility_json();
    let dialog = by_key(&modal_open, "new-item-dialog").expect("modal dialog");
    assert!(has_state(dialog, "modal"), "dialog should expose modal state");

    rt.click("modal-submit");
    let invalid_tree = rt.accessibility_json();
    let title_input = by_key(&invalid_tree, "draft-title").expect("title input");
    assert!(has_state(title_input, "invalid"), "empty submit should mark title input invalid");
    assert_eq!(
        title_input.get("description").and_then(Value::as_str),
        Some("Title is required"),
        "described_by should expose the validation error on the field"
    );
    let announcer = find_node(&invalid_tree, &|n| {
        n.get("role").and_then(Value::as_str) == Some("status")
            && n.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name.contains("Title is required"))
    })
    .expect("assertive live-region announcement for validation error");
    assert!(has_state(announcer, "live-assertive"), "validation error should announce assertively");

    // Escape closes the modal and returns focus to the trigger button.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(DT);
    let after_escape = rt.accessibility_json();
    assert!(by_key(&after_escape, "new-item-dialog").is_none(), "Escape should close modal");
    let trigger = by_key(&after_escape, "new-item").expect("new-item trigger");
    assert!(has_state(trigger, "focused"), "closing modal should restore focus to trigger");

    // Reopen, fill in a valid title, submit, and confirm the new item is created and focused.
    rt.click("new-item");
    type_text(&mut rt, "Ship migration guide");
    rt.click("modal-submit");
    let after_create = rt.accessibility_json();
    assert!(by_key(&after_create, "new-item-dialog").is_none());
    let created = by_key(&after_create, "item-5").expect("newly created row");
    assert!(has_state(created, "focused"), "submitting should focus the new row");
    assert!(has_state(created, "selected"), "submitting should select the new row");

    // Zero duplicate sibling keys and zero stale memo reuses across the entire session.
    assert!(rt.duplicate_keys().is_empty(), "duplicate keys: {:?}", rt.duplicate_keys());
    assert!(rt.stale_memo_reuses().is_empty(), "stale memos: {:?}", rt.stale_memo_reuses());
}

#[test]
fn load_error_shows_alert_and_recovers_on_retry() {
    let mut rt = app_with_delay(Duration::ZERO)
        .headless_runtime(SIZE, Env::new(true, 1.0));
    rt.verify_memos(MemoVerifyMode::STRICT);
    rt.frame(0.0);

    rt.update(|s, _| {
        s.fail_next_load = true;
        s.begin_load();
    });
    for _ in 0..200 {
        if matches!(rt.state.load, LoadState::Error(_)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        rt.frame(DT);
    }
    assert!(matches!(rt.state.load, LoadState::Error(_)));

    let err_tree = rt.accessibility_json();
    assert!(by_key(&err_tree, "load-error").is_some(), "error alert should render");

    rt.click("retry-load");
    wait_until_loaded(&mut rt);
    let recovered = rt.accessibility_json();
    assert!(by_key(&recovered, "item-1").is_some(), "retry should load items");
    assert!(rt.duplicate_keys().is_empty());
    assert!(rt.stale_memo_reuses().is_empty());
}