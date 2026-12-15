use super::*;

#[test]
fn a_view_that_sets_the_titlebar_the_window_opened_with_changes_nothing() {
    let base = Titlebar::new(36.0).traffic_lights(14.0, 15.0);
    let unset = TitlebarSet::default();
    let same = TitlebarSet { titlebar: Some(base), height: None };
    assert!(!same.changes(unset, Some(base)));
    assert!(!TitlebarSet { titlebar: None, height: Some(36.0) }.changes(unset, Some(base)));
    assert!(!unset.changes(unset, Some(base)));
}

#[test]
fn another_height_or_other_traffic_lights_change_it() {
    let base = Titlebar::new(48.0).traffic_lights(20.0, 25.0);
    let unset = TitlebarSet::default();
    assert!(TitlebarSet { titlebar: Some(Titlebar::new(36.0).traffic_lights(14.0, 15.0)), height: None }.changes(unset, Some(base)));
    assert!(TitlebarSet { titlebar: Some(Titlebar::new(48.0).traffic_lights(14.0, 15.0)), height: None }.changes(unset, Some(base)));
    assert!(TitlebarSet { titlebar: None, height: Some(52.0) }.changes(unset, Some(base)));
    // Lights the titlebar leaves to `App::chrome` against lights it places itself.
    assert!(TitlebarSet { titlebar: Some(Titlebar::new(48.0)), height: None }.changes(unset, Some(base)));
}

#[test]
fn a_window_without_a_titlebar_of_its_own_never_changes() {
    let set = TitlebarSet { titlebar: Some(Titlebar::new(36.0)), height: Some(40.0) };
    assert!(!set.changes(TitlebarSet::default(), None));
}

#[test]
fn controls_builder_defaults_true_and_is_tracked_by_titlebar_set() {
    let base = Titlebar::new(36.0);
    assert!(base.has_controls());
    let hidden = base.controls(false);
    assert!(!hidden.has_controls());
    assert!(hidden.controls(true).has_controls());

    let unset = TitlebarSet::default();
    let hide_set = TitlebarSet { titlebar: Some(hidden), height: None };
    assert!(hide_set.changes(unset, Some(base)));
    assert!(!hide_set.changes(unset, Some(hidden)));
    assert!(!TitlebarSet { titlebar: None, height: Some(44.0) }.over(hidden).has_controls());
    assert_eq!(hidden.mac_chrome(Chrome::DEFAULT), Chrome { full_size_content: true, drag_regions: true, traffic_lights: None });
}

#[test]
fn own_frame_builder_defaults_false_and_is_pinned_to_creation_base_by_titlebar_set() {
    let base = Titlebar::new(40.0);
    assert!(!base.has_own_frame());
    let owned = base.own_frame(true);
    assert!(owned.has_own_frame());
    assert!(!owned.own_frame(false).has_own_frame());

    let unset = TitlebarSet::default();
    // Flipping only `own_frame` through `Cx::set_titlebar` does not change the live titlebar.
    assert!(!TitlebarSet { titlebar: Some(owned), height: None }.changes(unset, Some(base)));
    assert!(!TitlebarSet { titlebar: Some(base), height: None }.changes(unset, Some(owned)));
    assert!(!TitlebarSet { titlebar: Some(owned), height: None }.over(base).has_own_frame());
    assert!(TitlebarSet { titlebar: Some(Titlebar::new(52.0)), height: None }.over(owned).has_own_frame());
    assert_eq!(TitlebarSet { titlebar: Some(Titlebar::new(52.0)), height: None }.over(owned).height(), 52.0);
}
