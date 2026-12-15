//! Unit tests for `RUNE_DISABLE_A11Y` parsing and direct headless accessibility preservation.

use std::sync::Arc;

use super::config::parse_disable_a11y_env;
use crate::{Env, Runtime, col, text};

#[test]
fn parse_disable_a11y_env_accepts_truthy_values_case_insensitively() {
    for raw in [
        "1",
        "true",
        "TRUE",
        "True",
        "tRuE",
        "on",
        "ON",
        "On",
        "yes",
        "YES",
        "Yes",
        " 1 ",
        "\ttrue\n",
        "  ON  ",
        " yes\r\n",
    ] {
        assert!(
            parse_disable_a11y_env(raw),
            "expected {raw:?} to disable OS accessibility",
        );
    }
}

#[test]
fn parse_disable_a11y_env_rejects_falsy_empty_and_unknown_values() {
    for raw in [
        "",
        "   ",
        "\t\n",
        "0",
        " 0 ",
        "false",
        "FALSE",
        "False",
        "off",
        "OFF",
        "Off",
        "no",
        "NO",
        "No",
        "2",
        "-1",
        "true1",
        "1true",
        "y",
        "t",
        "enabled",
        "disable",
        "disabled",
        "garbage",
    ] {
        assert!(
            !parse_disable_a11y_env(raw),
            "expected {raw:?} to keep OS accessibility enabled",
        );
    }
}

#[test]
fn windowless_adapter_returns_none_when_env_disabled() {
    let wake: crate::Waker = Arc::new(|| {});
    assert!(
        super::Adapter::windowless_gated(wake, true).is_none(),
        "windowless OS adapter must not be created when RUNE_DISABLE_A11Y is set",
    );
}

#[test]
fn direct_runtime_accessibility_tree_stays_populated_without_os_adapter() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            col()
                .key("root")
                .child(text("Hello").key("greeting"))
                .child(crate::el().key("save").role("button").label("Save").size(80.0, 32.0))
        },
        (320.0, 200.0),
        Env::default(),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    assert!(
        !tree.nodes.is_empty(),
        "direct Runtime::accessibility_tree must remain populated",
    );
    assert!(
        tree.nodes.iter().any(|(_, node)| node.author_id() == Some("save")),
        "expected authored button node in direct accessibility_tree snapshot",
    );
    assert!(
        rt.core().host.a11y().is_none(),
        "direct accessibility_tree snapshot must not activate or retain A11yTree (0 B)",
    );
}
