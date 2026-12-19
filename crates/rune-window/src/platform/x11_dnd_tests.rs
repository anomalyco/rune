use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use super::{
    DND_FEEDBACK_ACCEPTED, DND_FEEDBACK_REJECTED, DND_FEEDBACK_UNKNOWN, DeferOutcome,
    PromisedPositionStatus, X11PromisedDragGuard, decode_xdnd_position_root, defer_pending_status,
    lookup_x11_promised_drag, pack_dnd_drop_root, store_feedback_and_take_pending,
    unpack_dnd_drop_root, x11_promised_drop_accepted, x11_promised_position_status,
};

#[test]
fn guard_register_lookup_release_and_stale_drop_lifecycle() {
    let xid = 0x55AA_0001;
    assert!(lookup_x11_promised_drag(xid).is_none());

    let first = X11PromisedDragGuard::register(xid, Arc::from([PathBuf::from("a.pdf")]));
    assert_eq!(first.source_window(), xid);
    let (paths, released) = lookup_x11_promised_drag(xid).expect("registered");
    assert_eq!(paths, vec![PathBuf::from("a.pdf")]);
    assert!(!released.load(Ordering::Acquire));

    first.mark_drop_released();
    assert!(released.load(Ordering::Acquire));

    // A newer guard reusing the same XID must not be evicted when the stale guard drops.
    let second = X11PromisedDragGuard::register(xid, Arc::from([PathBuf::from("b.pdf")]));
    drop(first);
    let (paths2, released2) = lookup_x11_promised_drag(xid).expect("second still registered");
    assert_eq!(paths2, vec![PathBuf::from("b.pdf")]);
    assert!(!released2.load(Ordering::Acquire));

    drop(second);
    assert!(lookup_x11_promised_drag(xid).is_none());
}

#[test]
fn promised_drop_acceptance_enforces_release_and_feedback_for_managed_windows() {
    // Unreleased (e.g. spoofed XdndDrop) always rejects.
    assert!(!x11_promised_drop_accepted(false, DND_FEEDBACK_ACCEPTED, true));
    assert!(!x11_promised_drop_accepted(false, DND_FEEDBACK_UNKNOWN, false));

    // Managed window rejects 0 ms drop while UNKNOWN or when explicitly REJECTED.
    assert!(!x11_promised_drop_accepted(true, DND_FEEDBACK_UNKNOWN, true));
    assert!(!x11_promised_drop_accepted(true, DND_FEEDBACK_REJECTED, true));
    assert!(x11_promised_drop_accepted(true, DND_FEEDBACK_ACCEPTED, true));

    // Unmanaged window accepts once released.
    assert!(x11_promised_drop_accepted(true, DND_FEEDBACK_UNKNOWN, false));
}

#[test]
fn promised_position_status_and_dekker_feedback_handoff() {
    assert_eq!(
        x11_promised_position_status(DND_FEEDBACK_UNKNOWN, true),
        PromisedPositionStatus::Defer
    );
    assert_eq!(
        x11_promised_position_status(DND_FEEDBACK_UNKNOWN, false),
        PromisedPositionStatus::Accept
    );
    assert_eq!(
        x11_promised_position_status(DND_FEEDBACK_ACCEPTED, true),
        PromisedPositionStatus::Accept
    );
    assert_eq!(
        x11_promised_position_status(DND_FEEDBACK_REJECTED, true),
        PromisedPositionStatus::Reject
    );

    // Normal deferred path: XdndPosition defers, then set_x11_dnd_feedback claims the source once.
    let feedback = AtomicU8::new(DND_FEEDBACK_UNKNOWN);
    let pending = AtomicU32::new(0);
    assert_eq!(defer_pending_status(&feedback, &pending, 77), DeferOutcome::Deferred);
    assert_eq!(store_feedback_and_take_pending(&feedback, &pending, true), Some(77));
    assert_eq!(store_feedback_and_take_pending(&feedback, &pending, true), None);

    // Race path: feedback written just before defer_pending_status arms pending_source.
    let feedback = AtomicU8::new(DND_FEEDBACK_REJECTED);
    let pending = AtomicU32::new(0);
    assert_eq!(defer_pending_status(&feedback, &pending, 88), DeferOutcome::SendNow(false));
    assert_eq!(pending.load(Ordering::Acquire), 0);

    // Race path: feedback already accepted before defer_pending_status.
    let feedback = AtomicU8::new(DND_FEEDBACK_ACCEPTED);
    let pending = AtomicU32::new(0);
    assert_eq!(defer_pending_status(&feedback, &pending, 99), DeferOutcome::SendNow(true));
    assert_eq!(pending.load(Ordering::Acquire), 0);
}

#[test]
fn drop_root_position_packing_preserves_origin_negative_and_extremes() {
    assert_eq!(unpack_dnd_drop_root(0), None);
    for (x, y) in [(0, 0), (123, 456), (-1, -1), (-320, 1080), (i16::MIN, i16::MAX)] {
        let packed = pack_dnd_drop_root(x, y);
        assert_ne!(packed, 0);
        assert_eq!(unpack_dnd_drop_root(packed), Some((i32::from(x), i32::from(y))));

        let wire = ((x as u16 as u32) << 16) | (y as u16 as u32);
        assert_eq!(decode_xdnd_position_root(wire), (x, y));
    }
}
