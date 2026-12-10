use super::*;
use crate::{Key, KeyEvent, Mods};

#[test]
fn view_baseline_point_preserves_top_down_y_in_flipped_views() {
    assert_eq!(
        view_baseline_point([42.5, 118.25], (800.0, 600.0), true),
        [42.5, 118.25],
    );
    assert_eq!(
        view_baseline_point([0.0, 0.0], (800.0, 600.0), true),
        [0.0, 0.0],
    );
    assert_eq!(
        view_baseline_point([800.0, 600.0], (800.0, 600.0), true),
        [800.0, 600.0],
    );
}

#[test]
fn view_baseline_point_inverts_y_in_unflipped_views() {
    assert_eq!(
        view_baseline_point([42.5, 118.25], (800.0, 600.0), false),
        [42.5, 481.75],
    );
    assert_eq!(
        view_baseline_point([10.0, 0.0], (800.0, 600.0), false),
        [10.0, 600.0],
    );
    assert_eq!(
        view_baseline_point([10.0, 600.0], (800.0, 600.0), false),
        [10.0, 0.0],
    );
}

#[test]
fn view_baseline_point_sanitizes_non_finite_values() {
    assert_eq!(
        view_baseline_point([f64::NAN, f64::INFINITY], (800.0, 600.0), true),
        [0.0, 0.0],
    );
    assert_eq!(
        view_baseline_point([12.0, f64::NEG_INFINITY], (800.0, 600.0), false),
        [12.0, 600.0],
    );
    assert_eq!(
        view_baseline_point([12.0, 20.0], (800.0, f64::NAN), false),
        [12.0, -20.0],
    );
}

#[test]
fn effective_font_size_keeps_positive_finite_and_falls_back_to_system_default() {
    assert_eq!(effective_font_size(14.5), 14.5);
    assert_eq!(effective_font_size(0.0), 0.0);
    assert_eq!(effective_font_size(-12.0), 0.0);
    assert_eq!(effective_font_size(f32::NAN), 0.0);
    assert_eq!(effective_font_size(f32::INFINITY), 0.0);
}

#[test]
fn is_lookup_chord_matches_only_plain_ctrl_cmd_d() {
    let ctrl_cmd = Mods { ctrl: true, cmd: true, logo: true, ..Mods::default() };
    assert!(is_lookup_chord(&KeyEvent { key: Key::Command('d'), mods: ctrl_cmd }));
    assert!(is_lookup_chord(&KeyEvent { key: Key::Command('D'), mods: ctrl_cmd }));
    assert!(!is_lookup_chord(&KeyEvent { key: Key::Command('c'), mods: ctrl_cmd }));
    assert!(!is_lookup_chord(&KeyEvent {
        key: Key::Command('d'),
        mods: Mods { cmd: true, logo: true, ..Mods::default() },
    }));
    assert!(!is_lookup_chord(&KeyEvent {
        key: Key::Command('d'),
        mods: Mods { ctrl: true, ..Mods::default() },
    }));
    assert!(!is_lookup_chord(&KeyEvent {
        key: Key::Command('d'),
        mods: Mods { shift: true, ..ctrl_cmd },
    }));
    assert!(!is_lookup_chord(&KeyEvent {
        key: Key::Command('d'),
        mods: Mods { alt: true, ..ctrl_cmd },
    }));
}

#[test]
fn build_attributed_word_preserves_multibyte_text() {
    autoreleasepool(|_| {
        let attr = build_attributed_word("café", 16.0);
        assert_eq!(attr.string().to_string(), "café");
    });
}