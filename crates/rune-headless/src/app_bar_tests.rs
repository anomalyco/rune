use rune::ScrollSource;

use super::*;

#[test]
fn tracks_scroll_with_hysteresis_ignores_programmatic_and_snaps() {
    let mut st = AppBarState::new(
        AppBarConfig::default()
            .mode(AppBarMode::CollapseToPinnedRow)
            .collapsible_height(50.0)
            .pinned_height(40.0)
            .hide_threshold(10.0)
            .show_threshold(5.0),
    );

    // Initial baseline.
    let _ = st.step(AppBarEvent::Scroll { offset_y: 0.0, max_y: 1000.0, source: ScrollSource::None });
    assert_eq!(st.collapse_fraction(), 0.0);
    assert_eq!(st.visible_height(), 90.0);

    // Below hide threshold: stays shown.
    let _ = st.step(AppBarEvent::Scroll { offset_y: 8.0, max_y: 1000.0, source: ScrollSource::Direct });
    assert_eq!(st.collapse_fraction(), 0.0);

    // Past hide threshold: tracks 1:1 (35 - 10 = 25 pt -> 0.5).
    let _ = st.step(AppBarEvent::Scroll { offset_y: 35.0, max_y: 1000.0, source: ScrollSource::Direct });
    assert!((st.collapse_fraction() - 0.5).abs() < 1e-5);
    assert!((st.offset_y() - -25.0).abs() < 1e-5);
    assert!((st.visible_height() - 65.0).abs() < 1e-5);

    // Programmatic restore moves only the baseline, keeping collapse state.
    let _ = st.step(AppBarEvent::Scroll {
        offset_y: 400.0,
        max_y: 1000.0,
        source: ScrollSource::Programmatic,
    });
    assert!((st.collapse_fraction() - 0.5).abs() < 1e-5);

    // Settle at 0.5 (with offset >= collapsible_height) snaps hidden (1.0), keeping pinned row.
    let fx: Vec<_> = st.step(AppBarEvent::Settle).into_iter().collect();
    assert!(fx.contains(&AppBarEffect::SnapTo(1.0)));
    assert_eq!(st.collapse_fraction(), 1.0);
    assert_eq!(st.visible_height(), 40.0);

    // Scroll up past show_threshold (5 pt): 400 -> 380 => 15 pt revealed => 35/50 = 0.7.
    let _ = st.step(AppBarEvent::Scroll {
        offset_y: 380.0,
        max_y: 1000.0,
        source: ScrollSource::Momentum,
    });
    assert!((st.collapse_fraction() - 0.7).abs() < 1e-5);

    // Focus inside the bar and keep_shown both force it visible.
    let _ = st.step(AppBarEvent::FocusWithin(true));
    assert_eq!(st.collapse_fraction(), 0.0);
    let _ = st.step(AppBarEvent::FocusWithin(false));
    let _ = st.step(AppBarEvent::SetKeepShown(true));
    let _ = st.step(AppBarEvent::Scroll {
        offset_y: 500.0,
        max_y: 1000.0,
        source: ScrollSource::Direct,
    });
    assert_eq!(st.collapse_fraction(), 0.0);
}

#[test]
fn pinned_mode_and_near_top_settle_stay_shown() {
    let mut pinned = AppBarState::new(AppBarConfig::default().mode(AppBarMode::Pinned));
    let _ = pinned.step(AppBarEvent::Scroll { offset_y: 0.0, max_y: 500.0, source: ScrollSource::None });
    let _ = pinned.step(AppBarEvent::Scroll { offset_y: 200.0, max_y: 500.0, source: ScrollSource::Direct });
    assert_eq!(pinned.collapse_fraction(), 0.0);

    let mut near_top = AppBarState::new(
        AppBarConfig::default().collapsible_height(60.0).hide_threshold(0.0),
    );
    let _ = near_top.step(AppBarEvent::Scroll { offset_y: 0.0, max_y: 500.0, source: ScrollSource::None });
    let _ = near_top.step(AppBarEvent::Scroll { offset_y: 40.0, max_y: 500.0, source: ScrollSource::Direct });
    assert!(near_top.collapse_fraction() > 0.5);
    let _ = near_top.step(AppBarEvent::Settle);
    assert_eq!(near_top.collapse_fraction(), 0.0, "must not snap hidden above collapsible_height");
}
