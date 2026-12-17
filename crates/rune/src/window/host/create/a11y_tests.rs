//! When a window or overlay creates its accessibility adapter and how `RUNE_DISABLE_A11Y` gates it.

use std::sync::Arc;

use super::a11y::{
    a11y_adapter_allowed, a11y_owed_for, initial_a11y_start, macos_post_frame_needs_a11y,
};
use crate::window::surface::native::A11yStart;
use crate::{Env, Runtime, col, text};

#[test]
fn after_first_frame_is_owed_only_once_the_frame_is_up_then_made() {
    let waiting = A11yStart::AfterFirstFrame;
    assert!(!waiting.owed(false), "not owed before the first frame");
    assert!(waiting.owed(true), "owed after the first frame");
    assert_eq!(waiting.made(), A11yStart::Made);
    assert!(!waiting.made().owed(true), "made once, never owed again");
    assert_eq!(A11yStart::default(), A11yStart::Made);
}

#[test]
fn made_starts_owed_to_nobody() {
    assert!(!A11yStart::Made.owed(true));
    assert_eq!(A11yStart::Made.made(), A11yStart::Made);
}

#[test]
fn host_adapter_creation_and_deferred_start_gate_when_env_disabled() {
    assert!(a11y_adapter_allowed(false));
    assert!(!a11y_adapter_allowed(true));

    assert_eq!(initial_a11y_start(false, false), A11yStart::AfterFirstFrame);
    assert_eq!(initial_a11y_start(true, false), A11yStart::Made);
    assert_eq!(initial_a11y_start(false, true), A11yStart::Made);
    assert_eq!(initial_a11y_start(true, true), A11yStart::Made);

    assert!(a11y_owed_for(A11yStart::AfterFirstFrame, true, false));
    assert!(!a11y_owed_for(A11yStart::AfterFirstFrame, false, false));
    assert!(!a11y_owed_for(A11yStart::AfterFirstFrame, true, true));
    assert!(!a11y_owed_for(A11yStart::Made, true, false));

    assert!(macos_post_frame_needs_a11y(A11yStart::AfterFirstFrame, false, false));
    assert!(!macos_post_frame_needs_a11y(A11yStart::AfterFirstFrame, true, false));
    assert!(!macos_post_frame_needs_a11y(A11yStart::AfterFirstFrame, false, true));
    assert!(!macos_post_frame_needs_a11y(A11yStart::Made, false, false));
}

#[test]
fn overlay_windowless_adapter_is_skipped_when_env_disabled_and_runtime_tree_stays_available() {
    let wake: crate::Waker = Arc::new(|| {});
    assert!(
        crate::a11y_host::Adapter::windowless_gated(wake, true).is_none(),
        "overlay windowless adapter creation must return None when RUNE_DISABLE_A11Y is enabled",
    );

    let mut rt = Runtime::new(
        (),
        |_, _| {
            col()
                .key("root")
                .child(text("Ready").key("status"))
                .child(crate::el().key("ok").role("button").label("OK").size(64.0, 28.0))
        },
        (240.0, 120.0),
        Env::default(),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    assert!(
        !tree.nodes.is_empty(),
        "Runtime::accessibility_tree must remain unaffected by OS adapter gating",
    );
    assert!(
        tree.nodes.iter().any(|(_, node)| node.author_id() == Some("ok")),
        "expected authored button in direct accessibility_tree",
    );
    assert!(
        rt.core().host.a11y_slot().is_none(),
        "headless accessibility_tree query must not allocate retained A11yTree state",
    );
}
