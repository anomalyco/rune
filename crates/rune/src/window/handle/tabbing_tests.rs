use super::WindowHandle;

#[test]
fn window_handle_tabbing_is_noop_when_unbound_or_closed() {
    let a = WindowHandle::new("doc-a");
    let b = WindowHandle::new("doc-b");

    assert_eq!(a.tabbing_identifier(), None);
    assert_eq!(a.tabbing_mode(), None);
    assert!(!a.add_tabbed_window(&b));
    assert!(!a.add_tabbed_window(&a));
    assert!(!a.merge_all_windows());
    assert!(!a.toggle_tab_bar());

    a.mark_closed(None);
    b.mark_closed(None);
    assert_eq!(a.tabbing_identifier(), None);
    assert_eq!(a.tabbing_mode(), None);
    assert!(!a.add_tabbed_window(&b));
    assert!(!a.merge_all_windows());
    assert!(!a.toggle_tab_bar());
}

#[test]
fn macos_tabbing_preserves_el_and_tx_size_budgets() {
    assert_eq!(std::mem::size_of::<crate::El>(), 192);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}
