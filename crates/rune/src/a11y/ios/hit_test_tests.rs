//! End-to-end iOS accessibility hit-test coverage and UIKit selector contract checks.

use std::sync::Arc;

use crate::a11y::ios::IosAdapter;
use crate::{Cx, El, Env, Runtime, Waker, el};

const IOS_A11Y_RS: &str = include_str!("../../platform/ios/accessibility.rs");
const IOS_A11Y_HIT_TEST_RS: &str = include_str!("../../platform/ios/accessibility/hit_test.rs");

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

fn button(name: &'static str, y: f32, h: f32) -> El {
    el().key(name)
        .role("button")
        .label(name)
        .absolute(40.0, y)
        .w(200.0)
        .h(h)
        .on_press(|_: &mut ()| {})
}

fn label_at(adapter: &IosAdapter, rt: &Runtime<()>, x: f64, y: f64) -> Option<String> {
    let id = adapter.hit_test_in_runtime(x, y, Some(rt.core()))?;
    adapter.element_by_node(id)?.label.clone()
}

#[test]
fn overlapping_buttons_hit_test_top_element_at_retina_scale() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .child(button("Covered", 300.0, 200.0))
            .child(button("Top", 440.0, 60.0))
    }

    let mut rt = Runtime::new((), view, (393.0, 852.0), Env::new(true, 3.0));
    rt.frame(0.0);
    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "HitTest");

    let order: Vec<&str> = adapter.elements().iter().filter_map(|e| e.label.as_deref()).collect();
    assert_eq!(order, vec!["Covered", "Top"]);

    assert_eq!(label_at(&adapter, &rt, 140.0, 470.0).as_deref(), Some("Top"));
    assert_eq!(label_at(&adapter, &rt, 140.0, 350.0).as_deref(), Some("Covered"));
    assert_eq!(label_at(&adapter, &rt, 10.0, 10.0), None);
}

#[test]
fn raised_earlier_sibling_wins_hit_test_via_layer_paint_order() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .child(button("Raised", 440.0, 60.0).raise())
            .child(button("Below", 300.0, 200.0))
    }

    let mut rt = Runtime::new((), view, (393.0, 852.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert!(!rt.core().paint.layer_paint_order().is_empty());

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "RaisedHitTest");

    assert_eq!(label_at(&adapter, &rt, 140.0, 470.0).as_deref(), Some("Raised"));
    assert_eq!(label_at(&adapter, &rt, 140.0, 350.0).as_deref(), Some("Below"));
}

#[test]
fn ios_rune_view_registers_only_public_accessibility_hit_test() {
    assert!(IOS_A11Y_RS.contains("hit_test::register_view_methods(builder);"));
    assert!(IOS_A11Y_RS.contains("hit_test::in_native_hit_test()"));
    assert!(IOS_A11Y_HIT_TEST_RS.contains("sel!(accessibilityHitTest:withEvent:)"));
    assert!(IOS_A11Y_HIT_TEST_RS.contains("c\"@@:{CGPoint=dd}@\""));
    assert!(IOS_A11Y_HIT_TEST_RS.contains("instancesRespondToSelector: sel!(accessibilityHitTest:withEvent:)"));
    assert!(!IOS_A11Y_HIT_TEST_RS.contains("_accessibilityHitTest"));
    assert!(!IOS_A11Y_HIT_TEST_RS.contains("sel!(accessibilityHitTest:)"));
}
