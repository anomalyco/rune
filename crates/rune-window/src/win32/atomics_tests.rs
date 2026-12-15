//! Unit tests for Win32 zero-alloc `InlineUtf16` key buffers and lock-free `WindowAtomics`.

use std::sync::Arc;

use super::keyboard::surrogate::InlineUtf16;
use super::state::{WindowFlags, WindowState};
use crate::window::{Theme, WindowAttributes};

#[test]
fn inline_utf16_handles_inline_spill_surrogates_and_long_utf8() {
    let mut buf = InlineUtf16::default();
    assert!(buf.is_empty());
    assert_eq!(buf.decode_smol(), None);

    // Inline BMP + emoji surrogate pair
    buf.push('a' as u16);
    buf.push(0xd83d);
    buf.push(0xde00);
    assert_eq!(buf.decode_smol().as_deref(), Some("a😀"));

    // Unpaired surrogate returns None (matches OsString::from_wide().into_string().ok())
    let mut lone = InlineUtf16::default();
    lone.push(0xd83d);
    assert_eq!(lone.decode_smol(), None);

    // Spill past 8 UTF-16 units and past 32 UTF-8 bytes
    let long = "日本語のテスト文字列です🚀🎉";
    let mut big = InlineUtf16::default();
    for u in long.encode_utf16() {
        big.push(u);
    }
    assert!(big.as_slice().len() > 8);
    assert_eq!(big.decode_smol().as_deref(), Some(long));

    // insert_front + pop round-trip
    let mut prep = InlineUtf16::default();
    prep.push(0xde00);
    prep.insert_front(0xd83d);
    assert_eq!(prep.decode_smol().as_deref(), Some("😀"));
    assert_eq!(prep.pop(), Some(0xde00));
    assert_eq!(prep.pop(), Some(0xd83d));
    assert!(prep.is_empty());
}

#[test]
fn window_atomics_track_scale_focus_and_visibility_without_mutex() {
    let mut ws = WindowState::new(&WindowAttributes::default(), 1.5, Theme::Dark, None);
    let atomics = Arc::clone(&ws.atomics);
    assert!((atomics.scale_factor() - 1.5).abs() < f64::EPSILON);
    assert!(!atomics.focused());
    assert!(!atomics.visible());

    ws.set_scale_factor(2.25);
    assert!((atomics.scale_factor() - 2.25).abs() < f64::EPSILON);

    assert!(!ws.set_active(true));
    assert!(!atomics.focused());
    assert!(ws.set_focused(true));
    assert!(atomics.focused());
    assert!(ws.set_active(false));
    assert!(!atomics.focused());

    ws.set_window_flags_in_place(|f| f.insert(WindowFlags::VISIBLE));
    assert!(atomics.visible());
    ws.set_window_flags_in_place(|f| f.remove(WindowFlags::VISIBLE));
    assert!(!atomics.visible());
}