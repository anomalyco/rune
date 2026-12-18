use super::{ElColdSlot, el};
use crate::cold::Cold;
use crate::memo::Built;
use crate::tooling::test_alloc::allocs;

#[test]
fn noop_focus_and_tab_setters_preserve_cold_sharing() {
    let selected = el()
        .position_in_set(1, 3)
        .focusable(true)
        .focus_selected(true)
        .role("tab");

    let clone = selected.clone();
    let before = allocs();
    let same = clone
        .position_in_set(1, 3)
        .focusable(true)
        .focus_selected(true)
        .role("tab");
    assert_eq!(allocs() - before, 0);
    assert!(ElColdSlot::cold_ptr_eq(&selected.cold, &same.cold));
    assert!(Cold::ptr_eq(&selected.cold.focus, &same.cold.focus));

    // Memoized placeholders keep their `Memo` slot unsplit and share `Cold<FocusSpec>`.
    let (built, _) = Built::new(selected.clone(), 1.0, false, None);
    let placeholder = built.placeholder(None);
    assert!(placeholder.cold.get_cold_only().is_none());
    let before = allocs();
    let hit = placeholder
        .position_in_set(1, 3)
        .focusable(true)
        .focus_selected(true)
        .role("tab");
    assert_eq!(allocs() - before, 0);
    assert!(hit.cold.get_cold_only().is_none());
    assert!(hit.cold.has_memo());
    assert!(ElColdSlot::cold_ptr_eq(&built.root.cold, &hit.cold));
    assert!(Cold::ptr_eq(&built.root.cold.focus, &hit.cold.focus));

    // Unselected tab: `focus_selected(false)` on non-empty `Cold<FocusSpec>` must not clone.
    let unselected = el()
        .position_in_set(2, 3)
        .focusable(true)
        .focus_selected(false)
        .role("tab");
    let clone = unselected.clone();
    let before = allocs();
    let same_unselected = clone
        .position_in_set(2, 3)
        .focusable(true)
        .focus_selected(false)
        .role("tab");
    assert_eq!(allocs() - before, 0);
    assert!(ElColdSlot::cold_ptr_eq(
        &unselected.cold,
        &same_unselected.cold,
    ));
    assert!(Cold::ptr_eq(
        &unselected.cold.focus,
        &same_unselected.cold.focus,
    ));

    // Changing only `position_in_set` forks `ElCold` while keeping `Cold<FocusSpec>` shared.
    let shifted = selected
        .clone()
        .position_in_set(2, 3)
        .focusable(true)
        .focus_selected(true)
        .role("tab");
    assert!(!ElColdSlot::cold_ptr_eq(&selected.cold, &shifted.cold));
    assert!(Cold::ptr_eq(&selected.cold.focus, &shifted.cold.focus));
    assert_eq!(
        shifted.cold.a11y.more.as_deref().and_then(|m| m.set),
        Some((2, 3)),
    );
    assert_eq!(
        selected.cold.a11y.more.as_deref().and_then(|m| m.set),
        Some((1, 3)),
    );
}

#[test]
fn focusable_opt_out_and_sibling_setters_preserve_semantics() {
    // `focusable(false)` on a bare element still allocates and records `opt_out = true`.
    let opted_out = el().focusable(false);
    assert!(!opted_out.cold.focus.enabled);
    assert!(opted_out.cold.focus.opt_out);
    let clone = opted_out.clone();
    let before = allocs();
    let same_out = clone.focusable(false);
    assert_eq!(allocs() - before, 0);
    assert!(Cold::ptr_eq(&opted_out.cold.focus, &same_out.cold.focus));

    // Flipping `focusable(true)` -> `focusable(false)` forks and does not mutate the original.
    let enabled = el().focusable(true);
    let flipped = enabled.clone().focusable(false);
    assert!(!Cold::ptr_eq(&enabled.cold.focus, &flipped.cold.focus));
    assert!(enabled.cold.focus.enabled);
    assert!(!enabled.cold.focus.opt_out);
    assert!(!flipped.cold.focus.enabled);
    assert!(flipped.cold.focus.opt_out);

    // Disabled elements stay `(enabled = false, opt_out = true)` without cloning on `focusable`.
    let disabled = el().disabled(true);
    let clone = disabled.clone();
    let before = allocs();
    let still_disabled = clone.focusable(true).focusable(false);
    assert_eq!(allocs() - before, 0);
    assert!(Cold::ptr_eq(
        &disabled.cold.focus,
        &still_disabled.cold.focus,
    ));
    assert!(!still_disabled.cold.focus.enabled);
    assert!(still_disabled.cold.focus.opt_out);

    // `focus_selected(false)` on a bare element stays empty; flipping `true` -> `false` mutates.
    let before = allocs();
    let bare = el()
        .focus_selected(false)
        .wheel_dismiss_below(false)
        .tab_index(0)
        .sorted(None);
    assert_eq!(allocs() - before, 0);
    assert!(bare.cold.is_empty());

    let sel = el().focus_selected(true);
    let cleared = sel.clone().focus_selected(false);
    assert!(!Cold::ptr_eq(&sel.cold.focus, &cleared.cold.focus));
    assert!(sel.cold.focus.selected);
    assert!(!cleared.cold.focus.selected);

    // `virtual_selected_row(None)` on a bare element records `Some(None)` (distinct from unset).
    let row_none = el().virtual_selected_row(None);
    assert_eq!(
        row_none
            .cold
            .focus
            .selected_row
            .as_ref()
            .map(Option::as_deref),
        Some(None)
    );
    let clone = row_none.clone();
    let before = allocs();
    let same_none = clone.virtual_selected_row(None);
    assert_eq!(allocs() - before, 0);
    assert!(Cold::ptr_eq(&row_none.cold.focus, &same_none.cold.focus));

    // Sibling setters skip `Rc::make_mut` when unchanged and fork when changed.
    let siblings = el()
        .tab_index(2)
        .wheel_dismiss_below(true)
        .space_activates_on_release(false)
        .virtual_selected_row(Some("row-a"));
    let clone = siblings.clone();
    let before = allocs();
    let same_siblings = clone
        .tab_index(2)
        .wheel_dismiss_below(true)
        .space_activates_on_release(false)
        .virtual_selected_row(Some("row-a"));
    assert_eq!(allocs() - before, 0);
    assert!(Cold::ptr_eq(
        &siblings.cold.focus,
        &same_siblings.cold.focus,
    ));

    let changed_row = siblings.clone().virtual_selected_row(Some("row-b"));
    assert!(!Cold::ptr_eq(&siblings.cold.focus, &changed_row.cold.focus));
    assert_eq!(
        changed_row
            .cold
            .focus
            .selected_row
            .as_ref()
            .map(Option::as_deref),
        Some(Some("row-b")),
    );
    let changed_space = siblings.clone().space_activates_on_release(true);
    assert_eq!(changed_space.cold.focus.press_on_space_release, Some(true));
    let changed_wheel = siblings.clone().wheel_dismiss_below(false);
    assert!(!changed_wheel.cold.focus.wheel_dismiss);
    let changed_tab = siblings.clone().tab_index(0);
    assert!(!Cold::ptr_eq(&siblings.cold.focus, &changed_tab.cold.focus));
    assert_eq!(changed_tab.cold.focus.order, 0);

    // Custom roles stored in `ElRare` skip `Rc::make_mut` when unchanged and fork when changed.
    let custom = el().role("custom-tab");
    let clone = custom.clone();
    let before = allocs();
    let same_custom = clone.role("custom-tab");
    assert_eq!(allocs() - before, 0);
    assert!(ElColdSlot::cold_ptr_eq(&custom.cold, &same_custom.cold));
    assert!(Cold::ptr_eq(&custom.cold.rare, &same_custom.cold.rare));
    let other_custom = custom.clone().role("other-tab");
    assert!(!Cold::ptr_eq(&custom.cold.rare, &other_custom.cold.rare));
    assert_eq!(other_custom.role_name(), "other-tab");
    assert_eq!(custom.role_name(), "custom-tab");
}
