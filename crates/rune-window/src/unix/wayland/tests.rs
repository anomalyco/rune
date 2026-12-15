//! Wayland backend unit tests covering cursor XCursor/SHM integration, `xdg_toplevel` WM
//! capabilities configure transitions, and `zwp_text_input_v3` protocol invariants.

use crate::dpi::LogicalSize;
use crate::event::Ime;
use crate::platform::wayland::{
    WaylandTextInputMachine, WaylandTextInputRequests, pad_argb8888_buffer,
    plan_wayland_cursor_surface, rgba_to_padded_premultiplied_argb8888,
};
use crate::window::{ImePurpose, WaylandWmCapabilities, WindowId};

use super::cursor::parse_xcursor;
use super::shm::rgba_to_premultiplied_argb8888;
use super::window::configure::{
    ConfirmedConfigure, XdgDecorationMode, XdgWindowStates, evaluate_configure,
    parse_wm_capabilities,
};

fn build_synthetic_xcursor(width: u32, height: u32, xhot: u32, yhot: u32, fill: [u8; 4]) -> Vec<u8> {
    const IMAGE_TYPE: u32 = 0xfffd_0002;
    let header_len: u32 = 16;
    let chunk_pos: u32 = header_len + 12;
    let pixel_count = (width as usize) * (height as usize);
    let mut bytes = Vec::with_capacity((chunk_pos as usize) + 36 + pixel_count * 4);
    bytes.extend_from_slice(b"Xcur");
    bytes.extend_from_slice(&header_len.to_le_bytes());
    bytes.extend_from_slice(&0x0001_0000u32.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    // TOC entry: type, subtype (nominal size), position.
    bytes.extend_from_slice(&IMAGE_TYPE.to_le_bytes());
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&chunk_pos.to_le_bytes());
    // Image chunk header (36 bytes).
    bytes.extend_from_slice(&36u32.to_le_bytes());
    bytes.extend_from_slice(&IMAGE_TYPE.to_le_bytes());
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&xhot.to_le_bytes());
    bytes.extend_from_slice(&yhot.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for _ in 0..pixel_count {
        bytes.extend_from_slice(&fill);
    }
    bytes
}

#[test]
fn xcursor_parse_plan_and_pad_produces_valid_3x_and_2x_shm_buffers() {
    let raw_64 = build_synthetic_xcursor(64, 64, 12, 18, [0x10, 0x20, 0x30, 0xff]);
    let img = parse_xcursor(&raw_64, 72).expect("parse 64x64 XCursor");
    let plan = plan_wayland_cursor_surface(img.width, img.height, img.xhot, img.yhot, 3.0, 4, true, false);
    assert_eq!((plan.buffer_width, plan.buffer_height, plan.buffer_scale), (66, 66, 3));
    assert_eq!((plan.hotspot_x, plan.hotspot_y), (4, 6));
    assert_eq!(plan.viewport_destination, None);
    let padded = pad_argb8888_buffer(&img.argb, img.width, img.height, plan.buffer_width, plan.buffer_height);
    assert_eq!(padded.len(), 66 * 66 * 4);
    assert_eq!(&padded[0..4], &[0x10, 0x20, 0x30, 0xff]);
    assert_eq!(&padded[(63 * 66 + 63) * 4..(63 * 66 + 63) * 4 + 4], &[0x10, 0x20, 0x30, 0xff]);
    assert_eq!(&padded[(63 * 66 + 64) * 4..(63 * 66 + 64) * 4 + 4], &[0, 0, 0, 0]);
    assert_eq!(&padded[(65 * 66) * 4..(65 * 66) * 4 + 4], &[0, 0, 0, 0]);

    let raw_odd = build_synthetic_xcursor(19, 25, 5, 7, [0xaa, 0xbb, 0xcc, 0xff]);
    let odd = parse_xcursor(&raw_odd, 48).expect("parse 19x25 XCursor");
    let plan_odd = plan_wayland_cursor_surface(odd.width, odd.height, odd.xhot, odd.yhot, 2.0, 4, false, false);
    assert_eq!((plan_odd.buffer_width, plan_odd.buffer_height, plan_odd.buffer_scale), (20, 26, 2));
    assert_eq!((plan_odd.hotspot_x, plan_odd.hotspot_y), (2, 3));
}

#[test]
fn padded_custom_cursor_rgba_conversion_matches_shm_premultiplication() {
    let rgba = [
        255, 0, 0, 255,
        120, 200, 80, 128,
        10, 20, 30, 0,
        255, 255, 255, 64,
    ];
    let mut direct = vec![0u8; rgba.len()];
    rgba_to_premultiplied_argb8888(&rgba, &mut direct);
    let same_size = rgba_to_padded_premultiplied_argb8888(&rgba, 2, 2, 2, 2);
    assert_eq!(same_size, direct);

    let padded = rgba_to_padded_premultiplied_argb8888(&rgba, 2, 2, 3, 3);
    assert_eq!(padded.len(), 3 * 3 * 4);
    assert_eq!(&padded[0..8], &direct[0..8]);
    assert_eq!(&padded[8..12], &[0, 0, 0, 0]);
    assert_eq!(&padded[12..20], &direct[8..16]);
    assert_eq!(&padded[20..36], &[0; 16]);
}

#[test]
fn confirmed_configure_wm_state_and_evaluate_configure_track_has_capabilities() {
    let before = ConfirmedConfigure {
        states: XdgWindowStates::ACTIVATED,
        decoration_mode: XdgDecorationMode::Client,
        capabilities: WaylandWmCapabilities::empty(),
        has_capabilities: false,
    };
    let after_empty = ConfirmedConfigure {
        capabilities: parse_wm_capabilities(&[]),
        has_capabilities: true,
        ..before
    };

    // Before wm_capabilities arrives on v5+, capabilities must be None (not Some(empty)).
    assert_eq!(before.wm_state(5).capabilities, None);
    assert_eq!(before.wm_state(4).capabilities, None);
    // Once advertised as empty on v5+, capabilities is Some(empty); on v4 it stays None.
    assert_eq!(after_empty.wm_state(5).capabilities, Some(WaylandWmCapabilities::empty()));
    assert_eq!(after_empty.wm_state(4).capabilities, None);

    // Transition from has_capabilities false -> true with empty caps must trigger reconfigure.
    let sz = LogicalSize::new(640, 480);
    let transition = evaluate_configure(5, Some(before), after_empty, sz, sz);
    assert!(transition.resized);

    // Repeating the same confirmed empty capabilities does not spuriously mark resized.
    let steady = evaluate_configure(5, Some(after_empty), after_empty, sz, sz);
    assert!(!steady.resized);
}

#[test]
fn wayland_text_input_end_to_end_leave_clears_preedit_without_wire_commit() {
    let wid = WindowId(99);
    let mut ti = WaylandTextInputMachine::new();
    let enter = ti.on_enter(wid, true, ImePurpose::Normal, Some((8, 12, 2, 16)));
    assert!(enter.requests.enable && enter.requests.commit);
    assert_eq!(enter.events, vec![(wid, Ime::Enabled)]);

    ti.on_preedit_string(Some("日本語".into()), 4, 1);
    assert_eq!(
        ti.on_done(ti.commit_serial()),
        vec![(wid, Ime::Preedit("日本語".into(), Some((0, 3))))]
    );

    let leave = ti.on_leave(wid);
    assert_eq!(leave.requests, WaylandTextInputRequests::default());
    assert_eq!(
        leave.events,
        vec![(wid, Ime::Preedit(String::new(), None)), (wid, Ime::Disabled)]
    );
}
