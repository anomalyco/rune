//! Unit tests for `RUNE_DISABLE_A11Y` parsing and direct headless accessibility preservation.

#[allow(unused_imports)]
use crate::a11y::a11y_ext::*;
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
        crate::a11y_host::Adapter::windowless_gated(wake, true).is_none(),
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

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "child process entrypoint for env_a11y_disabled_reads_process_env_in_isolated_child"]
fn env_a11y_disabled_child() {
    let Some(expected_raw) = rune_core::env::var("RUNE_TEST_EXPECT_A11Y_DISABLED") else {
        return;
    };
    let expected = match expected_raw.as_str() {
        "1" => true,
        "0" => false,
        other => panic!("unexpected RUNE_TEST_EXPECT_A11Y_DISABLED: {other:?}"),
    };
    assert_eq!(
        super::env_a11y_disabled(),
        expected,
        "env_a11y_disabled() must reflect process RUNE_DISABLE_A11Y",
    );
    assert_eq!(
        super::env_a11y_disabled(),
        expected,
        "env_a11y_disabled() must return the cached OnceLock value on repeated reads",
    );
    if expected {
        let wake: crate::Waker = Arc::new(|| {});
        assert!(
            crate::a11y_host::Adapter::windowless(wake).is_none(),
            "Adapter::windowless must return None when RUNE_DISABLE_A11Y=1",
        );
        let mut rt = Runtime::new(
            (),
            |_, _| col().key("root").child(text("Still readable").key("msg")),
            (200.0, 100.0),
            Env::default(),
        );
        rt.frame(0.0);
        let tree = rt.accessibility_tree();
        assert!(
            !tree.nodes.is_empty(),
            "direct Runtime::accessibility_tree must remain populated under RUNE_DISABLE_A11Y=1",
        );
        assert!(
            rt.core().host.a11y().is_none(),
            "direct accessibility_tree must not allocate retained A11yTree under RUNE_DISABLE_A11Y=1",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn env_a11y_disabled_reads_process_env_in_isolated_child() {
    let exe = std::env::current_exe().expect("test binary path");
    for (env_val, expected) in [(Some("1"), "1"), (Some("0"), "0"), (None, "0")] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--exact")
            .arg("a11y::config_tests::env_a11y_disabled_child")
            .arg("--ignored")
            .arg("--nocapture")
            .env("RUNE_TEST_EXPECT_A11Y_DISABLED", expected);
        match env_val {
            Some(v) => {
                cmd.env("RUNE_DISABLE_A11Y", v);
            }
            None => {
                cmd.env_remove("RUNE_DISABLE_A11Y");
            }
        }
        let output = cmd.output().expect("spawn RUNE_DISABLE_A11Y child");
        assert!(
            output.status.success(),
            "RUNE_DISABLE_A11Y={env_val:?} expected={expected} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
