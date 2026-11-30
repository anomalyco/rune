use super::run_power_callback_guarded;

#[test]
fn power_callback_guard_returns_zero_on_panic_and_preserves_normal_return() {
    assert_eq!(run_power_callback_guarded(|| 0), 0);
    assert_eq!(run_power_callback_guarded(|| 42), 42);
    assert_eq!(run_power_callback_guarded(|| panic!("power waker panic")), 0);
    assert_eq!(run_power_callback_guarded(|| std::panic::panic_any(5u8)), 0);
}
