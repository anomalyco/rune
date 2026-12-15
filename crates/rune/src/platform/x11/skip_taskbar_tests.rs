use super::*;

#[test]
fn update_skip_taskbar_atoms_rejects_zero_atom() {
    assert_eq!(update_skip_taskbar_atoms(&[], 0, true), None);
    assert_eq!(update_skip_taskbar_atoms(&[10, 20], 0, true), None);
    assert_eq!(update_skip_taskbar_atoms(&[10, 20], 0, false), None);
}

#[test]
fn update_skip_taskbar_atoms_adds_preserves_order_and_dedupes() {
    assert_eq!(update_skip_taskbar_atoms(&[], 42, true), Some(vec![42]));
    assert_eq!(
        update_skip_taskbar_atoms(&[10, 20], 42, true),
        Some(vec![10, 20, 42])
    );
    assert_eq!(
        update_skip_taskbar_atoms(&[10, 42, 20], 42, true),
        Some(vec![10, 42, 20])
    );
    assert_eq!(
        update_skip_taskbar_atoms(&[0, 10, 10, 42, 0, 20, 42], 42, true),
        Some(vec![10, 42, 20])
    );
}

#[test]
fn update_skip_taskbar_atoms_removes_target_and_zero_preserving_other_states() {
    assert_eq!(update_skip_taskbar_atoms(&[], 42, false), Some(vec![]));
    assert_eq!(update_skip_taskbar_atoms(&[42], 42, false), Some(vec![]));
    assert_eq!(
        update_skip_taskbar_atoms(&[10, 42, 20], 42, false),
        Some(vec![10, 20])
    );
    assert_eq!(
        update_skip_taskbar_atoms(&[0, 42, 10, 10, 0, 42, 20], 42, false),
        Some(vec![10, 20])
    );
    assert_eq!(
        update_skip_taskbar_atoms(&[10, 20], 42, false),
        Some(vec![10, 20])
    );
}

#[test]
fn client_message_action_and_payload_match_ewmh_net_wm_state() {
    assert_eq!(client_message_action(true), NET_WM_STATE_ADD);
    assert_eq!(client_message_action(true), 1);
    assert_eq!(client_message_action(false), NET_WM_STATE_REMOVE);
    assert_eq!(client_message_action(false), 0);

    assert_eq!(client_message_data(0, true), None);
    assert_eq!(client_message_data(0, false), None);
    assert_eq!(client_message_data(99, true), Some([1, 99, 0, 1, 0]));
    assert_eq!(client_message_data(99, false), Some([0, 99, 0, 1, 0]));
}
