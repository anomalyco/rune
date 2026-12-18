use crate::dpi::{LogicalSize, PhysicalSize, Size};

use super::{MacosResizeAction, MacosResizeGate, initial_macos_content_size};

#[test]
fn initial_macos_content_size_clamps_min_and_max_and_preserves_defaults() {
    // Default size stays 800x600 when no size or limits are provided.
    assert_eq!(initial_macos_content_size(None, None, None, 2.0), (800.0, 600.0));

    // Requested size below Rune's default 420x400 minimum clamps before NSWindow creation (#9471).
    assert_eq!(
        initial_macos_content_size(
            Some(Size::Logical(LogicalSize::new(420.0, 300.0))),
            Some(Size::Logical(LogicalSize::new(420.0, 400.0))),
            None,
            2.0,
        ),
        (420.0, 400.0),
    );

    // Requested size above max_inner_size clamps down along each axis.
    assert_eq!(
        initial_macos_content_size(
            Some(Size::Logical(LogicalSize::new(1200.0, 900.0))),
            Some(Size::Logical(LogicalSize::new(420.0, 400.0))),
            Some(Size::Logical(LogicalSize::new(800.0, 600.0))),
            2.0,
        ),
        (800.0, 600.0),
    );

    // Requested size already within [min, max] is unchanged.
    assert_eq!(
        initial_macos_content_size(
            Some(Size::Logical(LogicalSize::new(640.0, 480.0))),
            Some(Size::Logical(LogicalSize::new(420.0, 400.0))),
            Some(Size::Logical(LogicalSize::new(800.0, 600.0))),
            2.0,
        ),
        (640.0, 480.0),
    );

    // Default 800x600 is also clamped when only min or max is supplied.
    assert_eq!(
        initial_macos_content_size(
            None,
            Some(Size::Logical(LogicalSize::new(1000.0, 700.0))),
            None,
            1.0,
        ),
        (1000.0, 700.0),
    );
    assert_eq!(
        initial_macos_content_size(
            None,
            None,
            Some(Size::Logical(LogicalSize::new(600.0, 400.0))),
            1.0,
        ),
        (600.0, 400.0),
    );

    // Physical sizes and limits resolve at the display scale factor before clamping.
    assert_eq!(
        initial_macos_content_size(
            Some(Size::Physical(PhysicalSize::new(840, 600))),
            Some(Size::Physical(PhysicalSize::new(840, 800))),
            Some(Size::Physical(PhysicalSize::new(1600, 1200))),
            2.0,
        ),
        (420.0, 400.0),
    );

    // Inverted bounds apply min then max (max wins), matching Size::clamp and RuneWindowDelegate.
    assert_eq!(
        initial_macos_content_size(
            Some(Size::Logical(LogicalSize::new(500.0, 500.0))),
            Some(Size::Logical(LogicalSize::new(700.0, 700.0))),
            Some(Size::Logical(LogicalSize::new(600.0, 450.0))),
            1.0,
        ),
        (600.0, 450.0),
    );
}

#[test]
fn macos_resize_gate_suppresses_init_and_drops_superseded_deferred_resizes() {
    let mut gate = MacosResizeGate::default();
    assert_eq!(gate, MacosResizeGate::Initializing);
    assert!(!gate.should_dispatch_deferred(0));
    assert!(!gate.should_dispatch_deferred(1));

    // Pre-ready frameDidChange: notifications (setContentView:, clamp, initial maximize) stay silent.
    assert_eq!(gate.on_frame_did_change(true), MacosResizeAction::Suppress);
    assert_eq!(gate.on_frame_did_change(false), MacosResizeAction::Suppress);
    assert_eq!(gate, MacosResizeGate::Initializing);

    // Transition to active once RuneWindowDelegate::new finishes setup.
    gate.mark_ready();
    assert_eq!(gate, MacosResizeGate::Active { generation: 0 });

    // Re-entrant resizes inside an active event handler queue deferred generations; only latest runs.
    assert_eq!(gate.on_frame_did_change(true), MacosResizeAction::QueueDeferred { generation: 1 });
    assert!(gate.should_dispatch_deferred(1));

    assert_eq!(gate.on_frame_did_change(true), MacosResizeAction::QueueDeferred { generation: 2 });
    assert!(!gate.should_dispatch_deferred(1));
    assert!(gate.should_dispatch_deferred(2));

    // Calling mark_ready again does not rewind the active generation.
    gate.mark_ready();
    assert!(gate.should_dispatch_deferred(2));

    // A synchronous resize outside the event handler dispatches immediately and supersedes queued ones.
    assert_eq!(gate.on_frame_did_change(false), MacosResizeAction::DispatchImmediate);
    assert!(!gate.should_dispatch_deferred(2));
    assert_eq!(gate, MacosResizeGate::Active { generation: 3 });

    // Wrapping past u64::MAX still advances generation cleanly.
    let mut wrapped = MacosResizeGate::Active { generation: u64::MAX };
    assert_eq!(wrapped.on_frame_did_change(true), MacosResizeAction::QueueDeferred { generation: 0 });
    assert!(!wrapped.should_dispatch_deferred(u64::MAX));
    assert!(wrapped.should_dispatch_deferred(0));
}
