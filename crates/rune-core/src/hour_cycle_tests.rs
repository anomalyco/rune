use super::*;

#[test]
fn hour_cycle_helpers_and_default() {
    assert_eq!(HourCycle::default(), HourCycle::H24);
    assert!(HourCycle::H24.is_24_hour());
    assert!(!HourCycle::H24.is_12_hour());
    assert!(HourCycle::H12.is_12_hour());
    assert!(!HourCycle::H12.is_24_hour());
    assert_eq!(HourCycle::from_is_24_hour(true), HourCycle::H24);
    assert_eq!(HourCycle::from_is_24_hour(false), HourCycle::H12);
}

#[test]
fn windows_time_format_parses_24h_12h_and_skips_quoted_literals() {
    assert_eq!(from_windows_time_format("HH:mm"), Some(HourCycle::H24));
    assert_eq!(from_windows_time_format("H:mm:ss"), Some(HourCycle::H24));
    assert_eq!(from_windows_time_format("HH'h'mm'm'"), Some(HourCycle::H24));
    assert_eq!(from_windows_time_format("h:mm a"), Some(HourCycle::H12));
    assert_eq!(from_windows_time_format("h:mm:ss tt"), Some(HourCycle::H12));
    assert_eq!(from_windows_time_format("hh:mm tt"), Some(HourCycle::H12));
    // Quoted `'H'` is literal text, not a 24-hour specifier.
    assert_eq!(from_windows_time_format("'H' h:mm"), Some(HourCycle::H12));
    assert_eq!(from_windows_time_format("'Hour' h:mm tt"), Some(HourCycle::H12));
    assert_eq!(from_windows_time_format("'' 'H' h:mm"), Some(HourCycle::H12));
    assert_eq!(from_windows_time_format("'It''s H' h:mm"), Some(HourCycle::H12));
    // Quoted `'h'` before unquoted `HH` must not misclassify as 12-hour.
    assert_eq!(from_windows_time_format("'h' HH:mm"), Some(HourCycle::H24));
    assert_eq!(from_windows_time_format("mm:ss"), None);
    assert_eq!(from_windows_time_format(""), None);
}

#[test]
fn apple_format_template_parses_ldml_hour_specifiers_and_quotes() {
    assert_eq!(from_apple_format_template("HH"), Some(HourCycle::H24));
    assert_eq!(from_apple_format_template("H"), Some(HourCycle::H24));
    assert_eq!(from_apple_format_template("k"), Some(HourCycle::H24));
    assert_eq!(from_apple_format_template("HH 'ч.'"), Some(HourCycle::H24));
    assert_eq!(from_apple_format_template("h a"), Some(HourCycle::H12));
    assert_eq!(from_apple_format_template("K a"), Some(HourCycle::H12));
    assert_eq!(from_apple_format_template("'H' h a"), Some(HourCycle::H12));
    assert_eq!(from_apple_format_template("'k' K a"), Some(HourCycle::H12));
    assert_eq!(from_apple_format_template("'h' k"), Some(HourCycle::H24));
    assert_eq!(from_apple_format_template(""), None);
}

#[test]
fn intl_hour_cycle_parses_ecma402_values() {
    assert_eq!(from_intl_hour_cycle("h23"), Some(HourCycle::H24));
    assert_eq!(from_intl_hour_cycle("h24"), Some(HourCycle::H24));
    assert_eq!(from_intl_hour_cycle(" H23 "), Some(HourCycle::H24));
    assert_eq!(from_intl_hour_cycle("h11"), Some(HourCycle::H12));
    assert_eq!(from_intl_hour_cycle("h12"), Some(HourCycle::H12));
    assert_eq!(from_intl_hour_cycle("H12"), Some(HourCycle::H12));
    assert_eq!(from_intl_hour_cycle(""), None);
    assert_eq!(from_intl_hour_cycle("24h"), None);
    assert_eq!(from_intl_hour12(true), HourCycle::H12);
    assert_eq!(from_intl_hour12(false), HourCycle::H24);
}

#[test]
fn gnome_clock_format_parses_24h_and_12h() {
    assert_eq!(from_gnome_clock_format("24h"), Some(HourCycle::H24));
    assert_eq!(from_gnome_clock_format("12h"), Some(HourCycle::H12));
    assert_eq!(from_gnome_clock_format(" 24H "), Some(HourCycle::H24));
    assert_eq!(from_gnome_clock_format(" 12H "), Some(HourCycle::H12));
    assert_eq!(from_gnome_clock_format(""), None);
    assert_eq!(from_gnome_clock_format("h23"), None);
}

#[test]
fn posix_and_locale_tags_respect_extensions_regions_and_precedence() {
    assert_eq!(from_locale_tag("en_US.UTF-8"), Some(HourCycle::H12));
    assert_eq!(from_locale_tag("en-AU"), Some(HourCycle::H12));
    assert_eq!(from_locale_tag("en-CA"), Some(HourCycle::H12));
    assert_eq!(from_locale_tag("fr-CA"), Some(HourCycle::H24));
    assert_eq!(from_locale_tag("en_GB.UTF-8"), Some(HourCycle::H24));
    assert_eq!(from_locale_tag("de_DE.UTF-8@euro"), Some(HourCycle::H24));
    assert_eq!(from_locale_tag("ja-JP"), Some(HourCycle::H24));
    assert_eq!(from_locale_tag("en-US-u-hc-h23"), Some(HourCycle::H24));
    assert_eq!(from_locale_tag("de-DE-u-hc-h12"), Some(HourCycle::H12));
    assert_eq!(from_locale_tag("C"), None);
    assert_eq!(from_locale_tag("C.UTF-8"), None);
    assert_eq!(from_locale_tag("POSIX"), None);
    assert_eq!(from_locale_tag(""), None);

    // LC_ALL overrides LC_TIME and LANG.
    assert_eq!(
        from_posix_env(|name| match name {
            "LC_ALL" => Some("de_DE.UTF-8".to_owned()),
            "LC_TIME" => Some("en_US.UTF-8".to_owned()),
            "LANG" => Some("en_US.UTF-8".to_owned()),
            _ => None,
        }),
        Some(HourCycle::H24),
    );
    // LC_TIME overrides LANG.
    assert_eq!(
        from_posix_env(|name| match name {
            "LC_TIME" => Some("en_US.UTF-8".to_owned()),
            "LANG" => Some("de_DE.UTF-8".to_owned()),
            _ => None,
        }),
        Some(HourCycle::H12),
    );
    // Explicit LC_TIME=C overrides LANG=en_US.UTF-8.
    assert_eq!(
        from_posix_env(|name| match name {
            "LC_TIME" => Some("C.UTF-8".to_owned()),
            "LANG" => Some("en_US.UTF-8".to_owned()),
            _ => None,
        }),
        None,
    );
}

#[test]
fn android_store_tracks_live_is24hour_updates() {
    clear_android_hour_cycle();
    assert_eq!(android_hour_cycle(), None);
    assert_eq!(set_android_is_24_hour(false), HourCycle::H12);
    assert_eq!(android_hour_cycle(), Some(HourCycle::H12));
    assert_eq!(set_android_is_24_hour(true), HourCycle::H24);
    assert_eq!(android_hour_cycle(), Some(HourCycle::H24));
    assert_eq!(set_android_hour_cycle(HourCycle::H12), HourCycle::H12);
    assert_eq!(android_hour_cycle(), Some(HourCycle::H12));
    clear_android_hour_cycle();
    assert_eq!(android_hour_cycle(), None);
}
