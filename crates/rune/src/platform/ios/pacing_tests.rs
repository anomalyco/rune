#[test]
fn display_link_enables_fallback_pacer_on_all_ios_builds() {
    let src = include_str!("display_link.rs");
    assert!(
        !src.contains("target_abi"),
        "display_link.rs must run the Pacer watchdog on physical iOS devices as well as simulators"
    );
    for hook in [
        "PacingEvent::NativeTick",
        "PacingEvent::Pause",
        "PacingEvent::Resume",
        "PacingEvent::Invalidate",
    ] {
        assert!(
            src.contains(hook),
            "display_link.rs must keep {hook} wired for native yield, pause/background, and teardown"
        );
    }
}

#[test]
fn display_link_uses_linked_ns_run_loop_common_modes_constant() {
    let src = include_str!("display_link.rs");
    for forbidden in [
        "NSString::from_str(\"kCFRunLoop",
        "NSString::from_str(\"NSRunLoop",
        "ns_string!(\"kCFRunLoop",
        "ns_string!(\"NSRunLoop",
    ] {
        assert!(
            !src.contains(forbidden),
            "display_link.rs must pass the linked Foundation constant instead of constructing {forbidden}...)"
        );
    }
    assert!(
        src.contains("static NSRunLoopCommonModes: &'static NSString;"),
        "display_link.rs must link Foundation's NSRunLoopCommonModes extern static"
    );
    assert!(
        src.contains("forMode: NSRunLoopCommonModes"),
        "display_link.rs must pass NSRunLoopCommonModes directly to addToRunLoop:forMode:"
    );
}
