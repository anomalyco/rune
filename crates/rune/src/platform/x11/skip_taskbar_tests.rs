use super::*;
use winit::window::WindowLevel;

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
fn update_pre_map_state_atoms_preserves_above_below_modal_and_skip_taskbar() {
    const MODAL: u32 = 10;
    const SKIP: u32 = 42;
    const ABOVE: u32 = 77;
    const BELOW: u32 = 78;

    assert_eq!(window_level_atom_name(WindowLevel::Normal), None);
    assert_eq!(
        window_level_atom_name(WindowLevel::AlwaysOnTop),
        Some(b"_NET_WM_STATE_ABOVE".as_slice())
    );
    assert_eq!(
        window_level_atom_name(WindowLevel::AlwaysOnBottom),
        Some(b"_NET_WM_STATE_BELOW".as_slice())
    );

    // Picture-in-picture: always_on_top + skip_taskbar merges both atoms without dropping modal.
    assert_eq!(
        update_pre_map_state_atoms(&[MODAL], SKIP, true, ABOVE),
        Some(vec![MODAL, SKIP, ABOVE])
    );
    // Existing ABOVE is preserved and not duplicated when skip_taskbar is also requested.
    assert_eq!(
        update_pre_map_state_atoms(&[0, ABOVE, MODAL, ABOVE], SKIP, true, ABOVE),
        Some(vec![ABOVE, MODAL, SKIP])
    );
    // AlwaysOnBottom + skip_taskbar merges BELOW + SKIP cleanly.
    assert_eq!(
        update_pre_map_state_atoms(&[], SKIP, true, BELOW),
        Some(vec![SKIP, BELOW])
    );
    // Deferred map with always_on_top only (no skip_taskbar atom) preserves existing atoms + ABOVE.
    assert_eq!(
        update_pre_map_state_atoms(&[0, MODAL, MODAL], 0, false, ABOVE),
        Some(vec![MODAL, ABOVE])
    );
    // Neither atom present returns None.
    assert_eq!(update_pre_map_state_atoms(&[MODAL], 0, true, 0), None);
}

#[test]
fn client_message_action_payload_and_remap_strategy_match_ewmh() {
    assert_eq!(client_message_action(true), NET_WM_STATE_ADD);
    assert_eq!(client_message_action(true), 1);
    assert_eq!(client_message_action(false), NET_WM_STATE_REMOVE);
    assert_eq!(client_message_action(false), 0);

    assert_eq!(client_message_data(0, true), None);
    assert_eq!(client_message_data(0, false), None);
    assert_eq!(client_message_data(99, true), Some([1, 99, 0, 1, 0]));
    assert_eq!(client_message_data(99, false), Some([0, 99, 0, 1, 0]));

    assert_eq!(remap_strategy(true), RemapStrategy::WritePropertyBeforeMap);
    assert_eq!(remap_strategy(false), RemapStrategy::SendRootClientMessage);
}
