//! Unit tests for `rune_x11` wire encoding, `iov[-2..-1]` framing, XI2 byte-32
//! `full_sequence` splice, setup/reply/property/resource parsing, and hostname lookup.

use super::conn::{ExtensionInformation, ExtensionSet};
use super::errors::{ConnectionError, ErrorKind, ParseError};
use super::events::{Event, parse_xcb_event};
use super::extensions::{randr, render, xinput, xkb};
use super::ffi::{
    IOV_ARRAY_LEN, IOV_SCRATCH_SLOTS, STANDARD_MAX_REQUEST_BYTES, checked_request_wire_len,
    fill_iov,
};
use super::props::{local_hostname, properties, resource_manager};
use super::setup::{ImageOrder, Setup, VisualClass};
use super::wire::{wr_i16, wr_i32, wr_u16, wr_u32};
use super::xproto::{
    self, AtomEnum, ClientMessageData, ClientMessageEvent, ConfigureNotifyEvent, ConfigureWindowAux,
    CreateGCAux, CreateWindowAux, EventMask, IntoRawEvent, KeyButMask, SelectionNotifyEvent,
    StackMode,
};

#[test]
fn iov_framing_reserves_two_scratch_slots_copies_mutable_header_and_pads_to_4_bytes() {
    static STATIC_HDR: [u8; 8] = [18, 7, 0, 0, 1, 2, 3, 4];
    let p1 = [0xAAu8; 5]; // needs 3 pad bytes
    let p2 = [0xBBu8; 4]; // needs 0 pad bytes
    let p3 = [0xCCu8; 1]; // needs 3 pad bytes
    let mut hdr_word = [0u32; 1];
    let mut iov = [libc::iovec { iov_base: core::ptr::null_mut(), iov_len: 0 }; IOV_ARRAY_LEN];

    let count = fill_iov(&mut iov, &mut hdr_word, &STATIC_HDR, &[&p1, &p2, &p3]);
    assert_eq!(IOV_SCRATCH_SLOTS, 2);
    assert!(iov[0].iov_base.is_null() && iov[0].iov_len == 0);
    assert!(iov[1].iov_base.is_null() && iov[1].iov_len == 0);
    // First 4 bytes point to the aligned, stack-local mutable hdr_word (never immutable STATIC_HDR).
    assert_eq!(iov[2].iov_base, hdr_word.as_mut_ptr().cast());
    assert_ne!(iov[2].iov_base.cast_const(), STATIC_HDR.as_ptr().cast());
    assert_eq!(iov[2].iov_base.addr() % 4, 0);
    assert_eq!(iov[2].iov_len, 4);
    assert_eq!(hdr_word[0].to_ne_bytes(), [18, 7, 0, 0]);
    // hdr_word + hdr_tail + p1 + pad3 + p2 + p3 + pad3 = 7 iovecs
    assert_eq!(count, 7);
    assert_eq!(iov[3].iov_len, 4);
    assert_eq!(iov[4].iov_len, 5);
    assert_eq!(iov[5].iov_len, 3);
    assert_eq!(iov[6].iov_len, 4);
    assert_eq!(iov[7].iov_len, 1);
    assert_eq!(iov[8].iov_len, 3);
    let total_bytes: usize = iov[2..2 + count].iter().map(|v| v.iov_len).sum();
    assert_eq!(total_bytes % 4, 0);
    assert_eq!(total_bytes, 8 + 8 + 4 + 4);

    // 4-byte-only header omits the tail slot completely.
    static SHORT_HDR: [u8; 4] = [43, 0, 0, 0];
    let short_count = fill_iov(&mut iov, &mut hdr_word, &SHORT_HDR, &[]);
    assert_eq!(short_count, 1);
    assert_eq!(iov[2].iov_base, hdr_word.as_mut_ptr().cast());
    assert_eq!(iov[2].iov_len, 4);
}

#[test]
fn oversized_request_guard_accounts_for_padding_and_big_requests() {
    let exact_std = vec![0u8; STANDARD_MAX_REQUEST_BYTES - 4];
    assert_eq!(
        checked_request_wire_len(4, &[&exact_std], STANDARD_MAX_REQUEST_BYTES).unwrap(),
        STANDARD_MAX_REQUEST_BYTES
    );

    // 1 byte over standard 16-bit length pads to +4 bytes AND requires +4 bytes for BIG-REQUESTS.
    let over_std = vec![0u8; STANDARD_MAX_REQUEST_BYTES - 3];
    assert!(matches!(
        checked_request_wire_len(4, &[&over_std], STANDARD_MAX_REQUEST_BYTES + 4),
        Err(ConnectionError::MaximumRequestLengthExceeded)
    ));
    assert_eq!(
        checked_request_wire_len(4, &[&over_std], STANDARD_MAX_REQUEST_BYTES + 8).unwrap(),
        STANDARD_MAX_REQUEST_BYTES + 8
    );

    // Padding pushes a 5-byte payload over a 12-byte limit (8 header + 8 padded payload = 16).
    assert!(matches!(
        checked_request_wire_len(8, &[&[0u8; 5]], 12),
        Err(ConnectionError::MaximumRequestLengthExceeded)
    ));
    assert_eq!(checked_request_wire_len(8, &[&[0u8; 5]], 16).unwrap(), 16);
}

#[test]
fn truncated_replies_fail_without_unbounded_allocation() {
    // RENDER QueryPictFormats with u32::MAX num_formats
    let mut pf = vec![0u8; 32];
    wr_u32(&mut pf, 8, u32::MAX);
    assert_eq!(render::parse_pict_formats(&pf), Err(ParseError::InsufficientData));

    // RANDR GetMonitors with u32::MAX n_monitors
    let mut mon = vec![0u8; 32];
    wr_u32(&mut mon, 12, u32::MAX);
    assert_eq!(randr::parse_monitors(&mon), Err(ParseError::InsufficientData));

    // RANDR GetScreenResources with u16::MAX num_modes
    let mut sr = vec![0u8; 32];
    wr_u16(&mut sr, 20, u16::MAX);
    assert_eq!(randr::parse_screen_resources(&sr), Err(ParseError::InsufficientData));

    // XIQueryDevice with u16::MAX num_infos
    let mut qd = vec![0u8; 32];
    wr_u16(&mut qd, 8, u16::MAX);
    assert_eq!(xinput::parse_xi_query_device(&qd), Err(ParseError::InsufficientData));

    // XIQueryDevice with 1 info claiming u16::MAX num_classes
    let mut qd2 = vec![0u8; 44];
    wr_u16(&mut qd2, 8, 1);
    wr_u16(&mut qd2, 38, u16::MAX);
    assert_eq!(xinput::parse_xi_query_device(&qd2), Err(ParseError::InsufficientData));

    // Setup with overflowing counts on a bare 40-byte header
    let mut setup = vec![0u8; 40];
    setup[29] = u8::MAX; // formats_len
    assert_eq!(Setup::parse(&setup), Err(ParseError::InsufficientData));
    setup[29] = 0;
    setup[28] = u8::MAX; // roots_len
    assert_eq!(Setup::parse(&setup), Err(ParseError::InsufficientData));
}

#[test]
fn aux_packers_preserve_strict_ascending_bit_order() {
    let cw = CreateWindowAux::new()
        .cursor(99)
        .colormap(77)
        .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS)
        .override_redirect(1)
        .background_pixel(0x112233);
    let (mask, vals) = cw.pack();
    assert_eq!(mask, (1 << 1) | (1 << 9) | (1 << 11) | (1 << 13) | (1 << 14));
    assert_eq!(vals, vec![0x112233, 1, (EventMask::EXPOSURE | EventMask::KEY_PRESS).bits(), 77, 99]);

    let cfg = ConfigureWindowAux::new()
        .stack_mode(StackMode::ABOVE)
        .height(600)
        .x(-10)
        .width(800);
    let (cmask, cvals) = cfg.pack();
    assert_eq!(cmask, (1 << 0) | (1 << 2) | (1 << 3) | (1 << 6));
    assert_eq!(cvals, vec![(-10i32) as u32, 800, 600, 0]);

    let gc = CreateGCAux::new().graphics_exposures(0);
    let (gmask, gvals) = gc.pack();
    assert_eq!(gmask, 1 << 16);
    assert_eq!(gvals, vec![0]);
}

#[test]
fn setup_parser_decodes_vendor_formats_and_visuals() {
    let mut buf = vec![0u8; 40];
    buf[0] = 1; // status
    wr_u16(&mut buf, 2, 11);
    wr_u16(&mut buf, 4, 0);
    wr_u16(&mut buf, 24, 5); // vendor "X.Org" -> padded to 8
    wr_u16(&mut buf, 26, 16384);
    buf[28] = 1; // 1 root screen
    buf[29] = 1; // 1 pixmap format
    buf[30] = ImageOrder::LSB_FIRST.0;
    buf[34] = 8; // min_keycode
    buf[35] = 255; // max_keycode
    buf.extend_from_slice(b"X.Org\0\0\0");
    // 1 format (8 bytes): depth 32, bpp 32, pad 32
    buf.extend_from_slice(&[32, 32, 32, 0, 0, 0, 0, 0]);
    // 1 screen (40 bytes fixed)
    let mut screen = [0u8; 40];
    wr_u32(&mut screen, 0, 0x100); // root
    wr_u16(&mut screen, 20, 1920);
    wr_u16(&mut screen, 22, 1080);
    wr_u16(&mut screen, 24, 508);
    wr_u16(&mut screen, 26, 286);
    wr_u32(&mut screen, 32, 0x21); // root_visual
    screen[38] = 24; // root_depth
    screen[39] = 1; // 1 allowed depth
    buf.extend_from_slice(&screen);
    // 1 depth (8 bytes): depth 32, 1 visual
    let mut depth = [0u8; 8];
    depth[0] = 32;
    wr_u16(&mut depth, 2, 1);
    buf.extend_from_slice(&depth);
    // 1 visual (24 bytes): TrueColor ARGB
    let mut vis = [0u8; 24];
    wr_u32(&mut vis, 0, 0x42);
    vis[4] = VisualClass::TRUE_COLOR.0;
    vis[5] = 8;
    wr_u16(&mut vis, 6, 256);
    wr_u32(&mut vis, 8, 0x00ff_0000);
    wr_u32(&mut vis, 12, 0x0000_ff00);
    wr_u32(&mut vis, 16, 0x0000_00ff);
    buf.extend_from_slice(&vis);

    let setup = Setup::parse(&buf).expect("parse setup");
    assert_eq!(setup.vendor, b"X.Org");
    assert_eq!(setup.image_byte_order, ImageOrder::LSB_FIRST);
    assert_eq!((setup.min_keycode, setup.max_keycode), (8, 255));
    assert_eq!(setup.pixmap_formats.len(), 1);
    assert_eq!(setup.pixmap_formats[0].bits_per_pixel, 32);
    assert_eq!(setup.roots.len(), 1);
    assert_eq!(setup.roots[0].root, 0x100);
    assert_eq!(setup.roots[0].allowed_depths[0].visuals[0].visual_id, 0x42);
    assert_eq!(setup.roots[0].allowed_depths[0].visuals[0].class, VisualClass::TRUE_COLOR);
}

#[test]
fn core_events_and_error_kinds_round_trip() {
    let cfg = ConfigureNotifyEvent {
        response_type: xproto::CONFIGURE_NOTIFY_EVENT | 0x80,
        sequence: 19,
        event: 100,
        window: 101,
        above_sibling: 102,
        x: -24,
        y: 48,
        width: 1280,
        height: 720,
        border_width: 2,
        override_redirect: true,
    };
    let wire = cfg.serialize();
    let parsed = Event::parse(&wire, &ExtensionSet::default()).expect("parse ConfigureNotify");
    assert_eq!(parsed, Event::ConfigureNotify(cfg));

    let cm = ClientMessageEvent::new(32, 7, 88, [1u32, 2, 3, 4, 5]);
    let cm_wire = cm.into_raw_event();
    match Event::parse(&cm_wire, &ExtensionSet::default()).expect("parse ClientMessage") {
        Event::ClientMessage(got) => {
            assert_eq!(got.window, 7);
            assert_eq!(got.type_, 88);
            assert_eq!(got.data.as_data32(), [1, 2, 3, 4, 5]);
        }
        other => panic!("unexpected {other:?}"),
    }

    let sn = SelectionNotifyEvent {
        response_type: xproto::SELECTION_NOTIFY_EVENT,
        sequence: 3,
        time: 99,
        requestor: 11,
        selection: 22,
        target: 33,
        property: 44,
    };
    assert_eq!(
        Event::parse(&sn.into_raw_event(), &ExtensionSet::default()).expect("parse SelectionNotify"),
        Event::SelectionNotify(sn)
    );

    // X11 Error packet: Access (10) vs ShmBadSeg (shm_first_error + 0)
    let mut exts = ExtensionSet::default();
    exts.shm = Some(ExtensionInformation { major_opcode: 130, first_event: 65, first_error: 128 });
    let mut err_buf = [0u8; 32];
    err_buf[0] = 0;
    err_buf[1] = 10; // Access
    wr_u16(&mut err_buf, 2, 42);
    wr_u32(&mut err_buf, 4, 0xdeadbeef);
    wr_u16(&mut err_buf, 8, 1);
    err_buf[10] = 33;
    match parse_xcb_event(&err_buf, &exts).expect("parse access err") {
        Event::Error(e) => {
            assert_eq!(e.error_kind, ErrorKind::Access);
            assert_eq!(e.sequence, 42);
            assert_eq!(e.major_opcode, 33);
        }
        other => panic!("unexpected {other:?}"),
    }
    err_buf[1] = 128; // ShmBadSeg
    match parse_xcb_event(&err_buf, &exts).expect("parse shm err") {
        Event::Error(e) => assert_eq!(e.error_kind, ErrorKind::ShmBadSeg),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn xi2_generic_events_respect_libxcb_byte32_full_sequence_splice() {
    let mut exts = ExtensionSet::default();
    exts.xinput = Some(ExtensionInformation { major_opcode: 131, first_event: 0, first_error: 0 });

    // 1. XIDeviceEvent (Motion = 6) with 1 button word, 1 valuator mask word (bits 2 & 3), 2 Fp3232 axes.
    // libxcb layout: 0..32 header | 32..36 full_sequence (SENTINEL 0xCAFEBABE!) | 36..84 fixed tail |
    // 84..88 button_mask | 88..92 valuator_mask | 92..108 axisvalues (2 * 8B).
    let mut dev = vec![0u8; 108];
    dev[0] = 35; // GE_GENERIC_EVENT
    dev[1] = 131; // xi2 major_opcode
    wr_u16(&mut dev, 2, 77);
    wr_u32(&mut dev, 4, 18); // extra wire words beyond 32 bytes
    wr_u16(&mut dev, 8, 6); // XI_Motion
    wr_u16(&mut dev, 10, 2); // deviceid
    wr_u32(&mut dev, 12, 12345); // time
    wr_u32(&mut dev, 24, 0x5555); // event window
    wr_u32(&mut dev, 32, 0xCAFE_BABE); // libxcb full_sequence splice!
    let t = 36usize;
    wr_i32(&mut dev, t + 8, 100 << 16); // event_x = 100.0
    wr_i32(&mut dev, t + 12, 200 << 16); // event_y = 200.0
    wr_u16(&mut dev, t + 16, 1); // buttons_len = 1 word
    wr_u16(&mut dev, t + 18, 1); // valuators_len = 1 word
    wr_u16(&mut dev, t + 20, 9); // sourceid = 9
    wr_u32(&mut dev, t + 24, xinput::PointerEventFlags::POINTER_EMULATED.0);
    wr_u32(&mut dev, t + 48, 0b10); // button_mask
    wr_u32(&mut dev, t + 52, (1 << 2) | (1 << 3)); // valuator_mask: axes 2 and 3
    wr_i32(&mut dev, t + 56, 15);
    wr_u32(&mut dev, t + 60, 0x8000_0000); // 15.5
    wr_i32(&mut dev, t + 64, -3);
    wr_u32(&mut dev, t + 68, 0); // -3.0

    match parse_xcb_event(&dev, &exts).expect("parse XI_Motion") {
        Event::XinputMotion(m) => {
            assert_eq!(m.sequence, 77);
            assert_eq!(m.deviceid, 2);
            assert_eq!(m.event, 0x5555);
            assert_eq!(m.event_x, 100 << 16);
            assert_eq!(m.event_y, 200 << 16);
            assert_eq!(m.sourceid, 9);
            assert!(m.flags.contains(xinput::PointerEventFlags::POINTER_EMULATED));
            assert_eq!(m.valuator_mask, vec![(1 << 2) | (1 << 3)]);
            assert_eq!(
                m.axisvalues,
                vec![
                    xinput::Fp3232 { integral: 15, frac: 0x8000_0000 },
                    xinput::Fp3232 { integral: -3, frac: 0 },
                ]
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    // 2. XIRawEvent (RawMotion = 17): valuator_mask starts at byte 36 in libxcb (right after full_sequence!).
    let mut raw = vec![0u8; 36 + 4 + 16 + 16];
    raw[0] = 35;
    raw[1] = 131;
    wr_u16(&mut raw, 2, 88);
    wr_u32(&mut raw, 4, 9);
    wr_u16(&mut raw, 8, 17); // XI_RawMotion
    wr_u16(&mut raw, 10, 4); // deviceid
    wr_u32(&mut raw, 12, 54321);
    wr_u16(&mut raw, 20, 11); // sourceid
    wr_u16(&mut raw, 22, 1); // valuators_len = 1 word
    wr_u32(&mut raw, 32, 0xFFFF_FFFF); // libxcb full_sequence sentinel — MUST be skipped!
    wr_u32(&mut raw, 36, 0b11); // axes 0 and 1
    // axisvalues (cooked): (1, 0), (2, 0)
    wr_i32(&mut raw, 40, 1);
    wr_i32(&mut raw, 48, 2);
    // axisvalues_raw: (10, 0), (-20, 0)
    wr_i32(&mut raw, 56, 10);
    wr_i32(&mut raw, 64, -20);

    match parse_xcb_event(&raw, &exts).expect("parse XI_RawMotion") {
        Event::XinputRawMotion(r) => {
            assert_eq!(r.deviceid, 4);
            assert_eq!(r.valuator_mask, vec![0b11]);
            assert_eq!(r.axisvalues.len(), 2);
            assert_eq!(r.axisvalues_raw[0].integral, 10);
            assert_eq!(r.axisvalues_raw[1].integral, -20);
        }
        other => panic!("unexpected {other:?}"),
    }

    // 3. XIDeviceChangedEvent (DeviceChanged = 1) with ValuatorClass (44B) + ScrollClass (24B),
    // respecting libxcb's byte-32 full_sequence splice vs raw wire Event::parse.
    let mut dc = vec![0u8; 36 + 44 + 24];
    dc[0] = 35;
    dc[1] = 131;
    wr_u16(&mut dc, 2, 99); // sequence
    wr_u32(&mut dc, 4, (44 + 24) / 4); // extra 4-byte words
    wr_u16(&mut dc, 8, 1); // XI_DeviceChanged
    wr_u16(&mut dc, 10, 2); // deviceid (master)
    wr_u32(&mut dc, 12, 7777); // time
    wr_u16(&mut dc, 16, 2); // num_classes = 2
    wr_u16(&mut dc, 18, 7); // sourceid (slave)
    dc[20] = xinput::ChangeReason::SLAVE_SWITCH.0;
    wr_u32(&mut dc, 32, 0xDEAD_BEEF); // libxcb full_sequence sentinel — MUST be skipped!
    // class 0: ValuatorClass (type 2, len = 11 words = 44 bytes) at offset 36
    wr_u16(&mut dc, 36, 2);
    wr_u16(&mut dc, 38, 11);
    wr_u16(&mut dc, 40, 7); // sourceid
    wr_u16(&mut dc, 42, 3); // number
    wr_u32(&mut dc, 44, 412); // label atom
    wr_i32(&mut dc, 48, -100); // min.integral
    wr_i32(&mut dc, 56, 100); // max.integral
    wr_i32(&mut dc, 64, 45); // value.integral = 45.5
    wr_u32(&mut dc, 68, 0x8000_0000); // value.frac
    wr_u32(&mut dc, 72, 1000); // resolution
    dc[76] = 0; // mode = Relative
    // class 1: ScrollClass (type 3, len = 6 words = 24 bytes) at offset 80
    wr_u16(&mut dc, 80, 3);
    wr_u16(&mut dc, 82, 6);
    wr_u16(&mut dc, 84, 7); // sourceid
    wr_u16(&mut dc, 86, 3); // number
    wr_u16(&mut dc, 88, xinput::ScrollType::VERTICAL.0);
    wr_i32(&mut dc, 96, 15); // increment = 15.0

    match parse_xcb_event(&dc, &exts).expect("parse XI_DeviceChanged (xcb)") {
        Event::XinputDeviceChanged(ev) => {
            assert_eq!(ev.sequence, 99);
            assert_eq!(ev.deviceid, 2);
            assert_eq!(ev.time, 7777);
            assert_eq!(ev.sourceid, 7);
            assert_eq!(ev.reason, xinput::ChangeReason::SLAVE_SWITCH);
            assert_eq!(ev.classes.len(), 2);
            let val = ev.classes[0].data.as_valuator().expect("valuator class");
            assert_eq!(val.number, 3);
            assert_eq!(val.label, 412);
            assert_eq!(val.min.integral, -100);
            assert_eq!(val.max.integral, 100);
            assert_eq!(val.value, xinput::Fp3232 { integral: 45, frac: 0x8000_0000 });
            assert_eq!(val.resolution, 1000);
            assert_eq!(val.mode, 0);
            let scroll = ev.classes[1].data.as_scroll().expect("scroll class");
            assert_eq!(scroll.number, 3);
            assert_eq!(scroll.scroll_type, xinput::ScrollType::VERTICAL);
            assert_eq!(scroll.increment.integral, 15);
        }
        other => panic!("unexpected {other:?}"),
    }

    // Raw wire XI_DeviceChanged has no 4-byte full_sequence splice at bytes 32..36.
    let mut dc_wire = Vec::with_capacity(32 + 44 + 24);
    dc_wire.extend_from_slice(&dc[..32]);
    dc_wire.extend_from_slice(&dc[36..]);
    match Event::parse(&dc_wire, &exts).expect("parse XI_DeviceChanged (wire)") {
        Event::XinputDeviceChanged(ev) => {
            assert_eq!(ev.reason, xinput::ChangeReason::SLAVE_SWITCH);
            assert_eq!(
                ev.classes[0].data.as_valuator().expect("valuator").value,
                xinput::Fp3232 { integral: 45, frac: 0x8000_0000 },
            );
            assert_eq!(ev.classes[1].data.as_scroll().expect("scroll").increment.integral, 15);
        }
        other => panic!("unexpected {other:?}"),
    }

    // Truncated XI_DeviceChanged fails cleanly.
    assert_eq!(parse_xcb_event(&dc[..dc.len() - 4], &exts), Err(ParseError::InsufficientData));
}

#[test]
fn extension_events_and_replies_decode_correctly() {
    let mut exts = ExtensionSet::default();
    exts.xkb = Some(ExtensionInformation { major_opcode: 135, first_event: 85, first_error: 137 });
    exts.xfixes = Some(ExtensionInformation { major_opcode: 138, first_event: 87, first_error: 140 });

    let mut xkb = [0u8; 32];
    xkb[0] = 85;
    xkb[1] = 2; // StateNotify
    wr_u16(&mut xkb, 2, 12);
    xkb[10] = 0x05; // base_mods
    wr_i16(&mut xkb, 14, 1); // base_group
    xkb[18] = 2; // locked_group
    match parse_xcb_event(&xkb, &exts).expect("parse XkbStateNotify") {
        Event::XkbStateNotify(s) => {
            assert_eq!(u16::from(s.base_mods), 0x05);
            assert_eq!(s.base_group, 1);
            assert_eq!(s.locked_group, 2);
        }
        other => panic!("unexpected {other:?}"),
    }

    // RANDR GetOutputInfo has a 36-byte fixed header before lists
    let mut out = vec![0u8; 36 + 4 + 4 + 4];
    wr_u32(&mut out, 12, 77); // crtc
    wr_u32(&mut out, 16, 520); // mm_width
    wr_u32(&mut out, 20, 320); // mm_height
    wr_u16(&mut out, 26, 1); // num_crtcs
    wr_u16(&mut out, 28, 1); // num_modes
    wr_u16(&mut out, 34, 4); // name_len = 4 ("DP-1")
    wr_u32(&mut out, 36, 77);
    wr_u32(&mut out, 40, 1001);
    out[44..48].copy_from_slice(b"DP-1");
    let oi = randr::parse_output_info(&out).expect("parse output info");
    assert_eq!(oi.crtc, 77);
    assert_eq!(oi.modes, vec![1001]);
    assert_eq!(oi.name, b"DP-1");

    // XIQueryDevice ValuatorClass + ScrollClass parsing
    let mut qd = vec![0u8; 32 + 12 + 4 + 8 + 44 + 24];
    wr_u16(&mut qd, 8, 1); // num_infos = 1
    wr_u16(&mut qd, 32, 5); // deviceid = 5
    wr_u16(&mut qd, 38, 3); // num_classes = 3 (1 dummy + 1 valuator + 1 scroll)
    wr_u16(&mut qd, 40, 4); // name_len = 4
    qd[44..48].copy_from_slice(b"mice");
    // class 0: unknown type 99, len = 2 words (8 bytes)
    wr_u16(&mut qd, 48, 99);
    wr_u16(&mut qd, 50, 2);
    // class 1: ValuatorClass type 2, len = 11 words (44 bytes)
    wr_u16(&mut qd, 56, 2);
    wr_u16(&mut qd, 58, 11);
    wr_u16(&mut qd, 60, 5); // sourceid
    wr_u16(&mut qd, 62, 3); // number
    wr_i32(&mut qd, 84, -30); // value.integral = -30.0
    // class 2: ScrollClass type 3, len = 6 words (24 bytes)
    wr_u16(&mut qd, 100, 3);
    wr_u16(&mut qd, 102, 6);
    wr_u16(&mut qd, 104, 5); // sourceid
    wr_u16(&mut qd, 106, 3); // number
    wr_u16(&mut qd, 108, xinput::ScrollType::VERTICAL.0);
    wr_i32(&mut qd, 116, 15); // increment = 15.0
    let parsed_qd = xinput::parse_xi_query_device(&qd).expect("parse XIQueryDevice");
    let valuator = parsed_qd.infos[0].classes[1].data.as_valuator().expect("valuator class");
    assert_eq!(valuator.number, 3);
    assert_eq!(valuator.value.integral, -30);
    let scroll = parsed_qd.infos[0].classes[2].data.as_scroll().expect("scroll class");
    assert_eq!(scroll.number, 3);
    assert_eq!(scroll.scroll_type, xinput::ScrollType::VERTICAL);
    assert_eq!(scroll.increment.integral, 15);

    // RENDER QueryPictFormats
    let mut pf = vec![0u8; 32 + 28];
    wr_u32(&mut pf, 8, 1);
    wr_u32(&mut pf, 32, 0x33);
    pf[36] = render::PictType::DIRECT.0;
    pf[37] = 32;
    wr_u16(&mut pf, 40, 16); // red_shift
    wr_u16(&mut pf, 44, 8); // green_shift
    wr_u16(&mut pf, 48, 0); // blue_shift
    wr_u16(&mut pf, 52, 24); // alpha_shift
    let pfr = render::parse_pict_formats(&pf).expect("parse pict formats");
    assert_eq!(pfr.formats[0].id, 0x33);
    assert_eq!(pfr.formats[0].direct.alpha_shift, 24);

    // Check unused KeyButMask and ClientMessageData helpers stay exercised
    let km = KeyButMask::SHIFT | KeyButMask::BUTTON1;
    assert!(km.contains(KeyButMask::SHIFT));
    assert_eq!(ClientMessageData::from([1u16; 10]).as_data16(), [1u16; 10]);
}

#[test]
fn properties_and_resource_db_and_hostname_work() {
    let mut hints = properties::WmSizeHints::new();
    hints.min_size = Some((320, 240));
    hints.max_size = Some((1920, 1080));
    hints.aspect = Some((
        properties::AspectRatio { numerator: 16, denominator: 9 },
        properties::AspectRatio { numerator: 16, denominator: 9 },
    ));
    let words = hints.to_words();
    assert_eq!(words[0], (1 << 4) | (1 << 5) | (1 << 7));
    assert_eq!((words[5], words[6]), (320, 240));
    assert_eq!((words[11], words[12], words[13], words[14]), (16, 9, 16, 9));

    let mut raw_wm_hints = [0u32; 9];
    raw_wm_hints[0] = 1; // InputHint
    raw_wm_hints[1] = 1; // input = true
    let mut val = Vec::new();
    for w in raw_wm_hints {
        val.extend_from_slice(&w.to_ne_bytes());
    }
    let prop = xproto::GetPropertyReply {
        format: 32,
        sequence: 1,
        length: 9,
        type_: u32::from(AtomEnum::WM_HINTS),
        bytes_after: 0,
        value_len: 9,
        value: val,
    };
    let mut wmh = properties::WmHints::from_reply(&prop).expect("parse").expect("some");
    assert!(!wmh.urgent);
    wmh.urgent = true;
    let encoded = wmh.to_words();
    assert_eq!(encoded[0], 1 | (1 << 8));
    assert_eq!(encoded[1], 1);

    let db = resource_manager::Database::new_from_data(
        b"! comment\nXft.dpi: 96\n*dpi: 144\nXcursor.theme: Adwaita\nXft.dpi: 192\n",
    );
    assert_eq!(db.get_string("Xft.dpi", ""), Some("192"));
    assert_eq!(db.get_string("Xcursor.theme", "Xcursor.Theme"), Some("Adwaita"));
    assert_eq!(db.get_string("foo.bar.dpi", ""), Some("144"));

    // Xrm specificity: explicit tight name match beats a later loose wildcard.
    let spec = resource_manager::Database::new_from_data(
        b"Xft.dpi: 144\n*dpi: 96\nXft*rgba: rgb\nXft.rgba: bgr\n",
    );
    assert_eq!(spec.get_string("Xft.dpi", ""), Some("144"));
    assert_eq!(spec.get_string("Xft.rgba", ""), Some("bgr"));
    assert_eq!(spec.get_string("Other.dpi", ""), Some("96"));

    // Equal specificity tie-breaks to the later entry; tight name > tight class > ?.
    let prec = resource_manager::Database::new_from_data(
        b"?.dpi: 72\nXftClass.dpi: 120\nXft.dpi: 144\nXft.dpi: 168\n*dpi: 96\n",
    );
    assert_eq!(prec.get_string("Xft.dpi", "XftClass.Dpi"), Some("168"));
    let class_vs_q = resource_manager::Database::new_from_data(b"XftClass.dpi: 120\n?.dpi: 72\n");
    assert_eq!(class_vs_q.get_string("Other.dpi", "XftClass.Dpi"), Some("120"));

    // Trailing wildcard without component is ignored.
    let trailing = resource_manager::Database::new_from_data(b"Xft*: 99\n");
    assert_eq!(trailing.get_string("Xft.dpi", ""), None);

    // Loose wildcard matching chooses the earliest feasible position (highest lexicographic rank)
    // and respects tight suffixes without exponential backtracking.
    let multi = resource_manager::Database::new_from_data(b"*a*b: loose\n*a.b: tight\n");
    assert_eq!(multi.get_string("a.a.b", "A.A.B"), Some("loose"));
    let tight_only = resource_manager::Database::new_from_data(b"*a.b: tight\n");
    assert_eq!(tight_only.get_string("a.a.b", "A.A.B"), Some("tight"));

    let adversarial = format!("{}*c: 1\n", "*a".repeat(20));
    let adv_db = resource_manager::Database::new_from_data(adversarial.as_bytes());
    let long_name = vec!["a"; 40].join(".");
    let long_class = vec!["A"; 40].join(".");
    assert_eq!(adv_db.get_string(&long_name, &long_class), None);

    let adv_match = format!("{}*a: hit\n", "*a".repeat(20));
    let adv_match_db = resource_manager::Database::new_from_data(adv_match.as_bytes());
    assert_eq!(adv_match_db.get_string(&long_name, &long_class), Some("hit"));

    assert!(local_hostname().is_some_and(|h| !h.is_empty()));
}

#[test]
fn xrm_default_sources_follow_xdefaults_and_xenvironment_precedence() {
    use std::ffi::OsStr;

    let home = Some(OsStr::new("/h"));

    // 1. RESOURCE_MANAGER wins over .Xresources/.Xdefaults; .Xdefaults-<host> merges when XENVIRONMENT unset.
    let db1 = resource_manager::load_default_sources(
        b"Xft.dpi: 144\n",
        home,
        None,
        Some("workstation"),
        |p| match p.to_str()? {
            "/h/.Xresources" => Some(b"Xft.dpi: 96\n".to_vec()),
            "/h/.Xdefaults" => Some(b"Xft.dpi: 72\n".to_vec()),
            "/h/.Xdefaults-workstation" => Some(b"Xcursor.size: 32\n".to_vec()),
            _ => None,
        },
    );
    assert_eq!(db1.get_string("Xft.dpi", ""), Some("144"));
    assert_eq!(db1.get_string("Xcursor.size", ""), Some("32"));

    // 2. Absent RESOURCE_MANAGER and .Xresources -> falls back to .Xdefaults + .Xdefaults-<host>.
    let db2 = resource_manager::load_default_sources(
        b"",
        home,
        None,
        Some("workstation"),
        |p| match p.to_str()? {
            "/h/.Xdefaults" => Some(b"Xft.dpi: 120\nXcursor.theme: Breeze\n".to_vec()),
            "/h/.Xdefaults-workstation" => Some(b"Xcursor.theme: Adwaita\n".to_vec()),
            _ => None,
        },
    );
    assert_eq!(db2.get_string("Xft.dpi", ""), Some("120"));
    assert_eq!(db2.get_string("Xcursor.theme", ""), Some("Adwaita"));

    // 3. When XENVIRONMENT is set, it is read instead of .Xdefaults-<host>.
    let db3 = resource_manager::load_default_sources(
        b"",
        home,
        Some(OsStr::new("/h/custom.xenv")),
        Some("workstation"),
        |p| match p.to_str()? {
            "/h/.Xresources" => Some(b"Xft.dpi: 108\n".to_vec()),
            "/h/custom.xenv" => Some(b"Xft.dpi: 192\n".to_vec()),
            "/h/.Xdefaults-workstation" => Some(b"Xft.dpi: 48\nXcursor.size: 64\n".to_vec()),
            _ => None,
        },
    );
    assert_eq!(db3.get_string("Xft.dpi", ""), Some("192"));
    assert_eq!(db3.get_string("Xcursor.size", ""), None);
}

#[test]
fn wm_hints_accepts_8_word_legacy_and_9_word_properties() {
    let make_reply = |words: &[u32]| {
        let mut value = Vec::with_capacity(words.len() * 4);
        for &w in words {
            value.extend_from_slice(&w.to_ne_bytes());
        }
        xproto::GetPropertyReply {
            format: 32,
            sequence: 1,
            length: words.len() as u32,
            type_: u32::from(AtomEnum::WM_HINTS),
            bytes_after: 0,
            value_len: words.len() as u32,
            value,
        }
    };

    // 7 words: too short -> None
    assert_eq!(properties::WmHints::from_reply(&make_reply(&[0u32; 7])).unwrap(), None);

    // 8 words (legacy ICCCM pre-R4): accepted, window_group is None, WINDOW_GROUP_HINT cleared
    let legacy = [1 | (1 << 6), 1, 0, 0, 0, 0, 0, 0];
    let mut parsed_legacy =
        properties::WmHints::from_reply(&make_reply(&legacy)).unwrap().expect("8-word WM_HINTS");
    assert_eq!(parsed_legacy.window_group, None);
    assert!(!parsed_legacy.urgent);
    parsed_legacy.urgent = true;
    let out_legacy = parsed_legacy.to_words();
    assert_eq!(out_legacy[0], 1 | (1 << 8)); // WINDOW_GROUP_HINT cleared, XUrgencyHint set
    assert_eq!(out_legacy[1], 1);
    assert_eq!(out_legacy[8], 0);

    // 9 words: preserves window_group
    let full = [1 | (1 << 6), 1, 0, 0, 0, 0, 0, 0, 0x1234];
    let parsed_full =
        properties::WmHints::from_reply(&make_reply(&full)).unwrap().expect("9-word WM_HINTS");
    assert_eq!(parsed_full.window_group, Some(0x1234));
    assert_eq!(parsed_full.to_words()[8], 0x1234);
    assert_eq!(parsed_full.to_words()[0] & (1 << 6), 1 << 6);
}

#[test]
fn xkb_select_events_header_and_mapping_notify_decode_correctly() {
    let all_parts = xkb::MapPart::KEY_TYPES
        | xkb::MapPart::KEY_SYMS
        | xkb::MapPart::MODIFIER_MAP
        | xkb::MapPart::EXPLICIT_COMPONENTS
        | xkb::MapPart::KEY_ACTIONS
        | xkb::MapPart::KEY_BEHAVIORS
        | xkb::MapPart::VIRTUAL_MODS
        | xkb::MapPart::VIRTUAL_MOD_MAP;
    assert_eq!(xkb::MapPart::ALL, all_parts);
    assert_eq!(xkb::MapPart::ALL.0, 0x00ff);

    let mut assigned = xkb::MapPart::default();
    assigned |= xkb::MapPart::KEY_SYMS;
    assert_eq!(assigned, xkb::MapPart::KEY_SYMS);

    let events = xkb::EventType::NEW_KEYBOARD_NOTIFY
        | xkb::EventType::MAP_NOTIFY
        | xkb::EventType::STATE_NOTIFY;
    let hdr = xkb::encode_select_events_header(
        135,
        xkb::ID::USE_CORE_KBD.into(),
        xkb::EventType::default(),
        events,
        xkb::MapPart::ALL,
        xkb::MapPart::ALL,
    );
    assert_eq!(hdr[0], 135);
    assert_eq!(hdr[1], 1);
    assert_eq!(&hdr[4..6], &0x0100u16.to_ne_bytes());
    assert_eq!(&hdr[6..8], &0x0007u16.to_ne_bytes());
    assert_eq!(&hdr[8..10], &0x0000u16.to_ne_bytes());
    assert_eq!(&hdr[10..12], &0x0007u16.to_ne_bytes());
    assert_eq!(&hdr[12..14], &0x00ffu16.to_ne_bytes());
    assert_eq!(&hdr[14..16], &0x00ffu16.to_ne_bytes());

    let exts = ExtensionSet {
        xkb: Some(ExtensionInformation { major_opcode: 135, first_event: 85, first_error: 137 }),
        ..ExtensionSet::default()
    };
    for (raw_type, req, first, count) in [
        (xproto::MAPPING_NOTIFY_EVENT, xproto::Mapping::MODIFIER.0, 0u8, 0u8),
        (xproto::MAPPING_NOTIFY_EVENT, xproto::Mapping::KEYBOARD.0, 255, 1),
        (xproto::MAPPING_NOTIFY_EVENT | 0x80, xproto::Mapping::POINTER.0, 0, 0),
    ] {
        let mut raw = [0u8; 32];
        raw[0] = raw_type;
        wr_u16(&mut raw, 2, 42);
        raw[4] = req;
        raw[5] = first;
        raw[6] = count;
        match parse_xcb_event(&raw, &exts).expect("parse MappingNotify") {
            Event::MappingNotify(ev) => {
                assert_eq!(ev.response_type, raw_type);
                assert_eq!(ev.sequence, 42);
                assert_eq!(ev.request, req);
                assert_eq!(ev.first_keycode, first);
                assert_eq!(ev.count, count);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    let mut xkb_nkn = [0u8; 32];
    xkb_nkn[0] = 85;
    xkb_nkn[1] = 0;
    wr_u16(&mut xkb_nkn, 2, 7);
    wr_u32(&mut xkb_nkn, 4, 99);
    xkb_nkn[8] = 3;
    assert_eq!(
        parse_xcb_event(&xkb_nkn, &exts).expect("parse XkbNewKeyboardNotify"),
        Event::XkbNewKeyboardNotify(xkb::NewKeyboardNotifyEvent {
            sequence: 7,
            time: 99,
            device_id: 3,
        }),
    );

    let mut xkb_map = xkb_nkn;
    xkb_map[1] = 1;
    assert_eq!(
        parse_xcb_event(&xkb_map, &exts).expect("parse XkbMapNotify"),
        Event::XkbMapNotify(xkb::MapNotifyEvent { sequence: 7, time: 99, device_id: 3 }),
    );
}

#[test]
fn parse_xi_list_properties_valid_empty_and_truncated() {
    let mut buf = vec![0u8; 32 + 12];
    wr_u16(&mut buf, 8, 3);
    wr_u32(&mut buf, 32, 101);
    wr_u32(&mut buf, 36, 202);
    wr_u32(&mut buf, 40, 303);
    assert_eq!(
        xinput::parse_xi_list_properties(&buf).expect("parse XIListProperties"),
        xinput::XIListPropertiesReply { properties: vec![101, 202, 303] },
    );

    let empty = [0u8; 32];
    assert_eq!(
        xinput::parse_xi_list_properties(&empty).expect("empty XIListProperties"),
        xinput::XIListPropertiesReply { properties: Vec::new() },
    );

    assert_eq!(xinput::parse_xi_list_properties(&[0u8; 31]), Err(ParseError::InsufficientData));
    assert_eq!(xinput::parse_xi_list_properties(&buf[..43]), Err(ParseError::InsufficientData));

    let mut overflow = [0u8; 32];
    wr_u16(&mut overflow, 8, u16::MAX);
    assert_eq!(xinput::parse_xi_list_properties(&overflow), Err(ParseError::InsufficientData));
}

#[test]
fn with_connect_lock_serializes_concurrent_callers_and_recovers_from_poison() {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Barrier;

    const THREADS: usize = 8;
    const ITERS: usize = 32;

    let barrier = Barrier::new(THREADS);
    let active = AtomicUsize::new(0);
    let max_active = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                barrier.wait();
                for _ in 0..ITERS {
                    let seen = super::with_connect_lock(|| {
                        let cur = active.fetch_add(1, Ordering::AcqRel) + 1;
                        max_active.fetch_max(cur, Ordering::AcqRel);
                        std::thread::yield_now();
                        active.fetch_sub(1, Ordering::AcqRel);
                        cur
                    });
                    assert_eq!(seen, 1);
                    completed.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });

    assert_eq!(max_active.load(Ordering::Acquire), 1);
    assert_eq!(completed.load(Ordering::Relaxed), THREADS * ITERS);

    let panicked: std::thread::Result<u32> = std::panic::catch_unwind(|| {
        super::with_connect_lock(|| panic!("intentional panic to verify poison recovery"))
    });
    assert!(panicked.is_err());

    let after_poison = super::with_connect_lock(|| 42u32);
    assert_eq!(after_poison, 42);
}
