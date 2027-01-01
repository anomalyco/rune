use super::icon::{
    AttachPlacement, attach_placement, integer_buffer_scale, prepare_icon,
    rgba_to_premultiplied_argb8888,
};
use crate::drag_out::DragImage;

#[test]
fn buffer_scale_only_applies_when_integer_scale_divides_both_dimensions() {
    assert_eq!(integer_buffer_scale(64, 64, 1.0), 1);
    assert_eq!(integer_buffer_scale(64, 64, 2.0), 2);
    assert_eq!(integer_buffer_scale(63, 64, 2.0), 1);
    assert_eq!(integer_buffer_scale(64, 63, 2.0), 1);
    assert_eq!(integer_buffer_scale(90, 60, 3.0), 3);
    assert_eq!(integer_buffer_scale(64, 64, 1.5), 1);
}

#[test]
fn placement_uses_offset_on_v5_and_attach_on_v4() {
    assert_eq!(attach_placement((-12, -10), 4), AttachPlacement::AttachOffset { dx: -12, dy: -10 });
    assert_eq!(attach_placement((-12, -10), 5), AttachPlacement::SurfaceOffset { dx: -12, dy: -10 });
    assert_eq!(super::icon::offset_delta((-12, -10), (-20, -6)), (-8, 4));
    assert_eq!(super::icon::offset_delta((-12, -10), (-12, -10)), (0, 0));
    assert_eq!(super::icon::offset_delta((i32::MAX, i32::MIN), (-5, 5)), (i32::MIN, i32::MAX));
}

#[test]
fn rgba_to_premultiplied_argb8888_premultiplies_alpha() {
    let rgba = [255, 0, 128, 255, 255, 128, 64, 0, 200, 100, 50, 128];
    let argb = rgba_to_premultiplied_argb8888(&rgba);
    assert_eq!(argb.len(), 12);
    let px0 = u32::from_ne_bytes(argb[0..4].try_into().unwrap());
    let px1 = u32::from_ne_bytes(argb[4..8].try_into().unwrap());
    let px2 = u32::from_ne_bytes(argb[8..12].try_into().unwrap());
    assert_eq!(px0, 0xFFFF_0080);
    assert_eq!(px1, 0x0000_0000);
    assert_eq!(px2 >> 24, 128);
    assert_eq!((px2 >> 16) & 0xff, 100);
    assert_eq!((px2 >> 8) & 0xff, 50);
    assert_eq!(px2 & 0xff, 25);
}

#[cfg(feature = "png")]
#[test]
fn prepare_icon_decodes_png_and_computes_centered_and_element_offsets() {
    let rgba = vec![255u8; 40 * 20 * 4];
    let img = DragImage::rgba(40, 20, &rgba).unwrap();
    let prepared = prepare_icon(&img, [0.0, 0.0, 100.0, 50.0], (50.0, 25.0), 2.0).unwrap();
    assert_eq!((prepared.width, prepared.height, prepared.buffer_scale), (40, 20, 2));
    // Centered 20x10 pt icon under press (50, 25) -> top-left (40, 20) -> offset (-10, -5).
    assert_eq!(prepared.offset, (-10, -5));

    let over = img.clone().over_element();
    let prepared_el = prepare_icon(&over, [10.0, 5.0, 100.0, 50.0], (30.0, 20.0), 2.0).unwrap();
    // Anchored at element top-left (10, 5), press at (30, 20) -> offset (-20, -15).
    assert_eq!(prepared_el.offset, (-20, -15));

    // Explicit DragImage::hotspot(12, 18) pins (12, 18) directly under the pointer -> offset (-12, -18).
    let hot = img.hotspot(12.0, 18.0);
    let prepared_hot = prepare_icon(&hot, [10.0, 5.0, 100.0, 50.0], (300.0, 200.0), 2.0).unwrap();
    assert_eq!(prepared_hot.offset, (-12, -18));
    assert_eq!(prepared_hot.buffer_scale, 2);
    assert_eq!(prepared_hot.viewport_size, None);
}

#[cfg(not(feature = "png"))]
#[test]
fn prepare_icon_returns_none_without_png_feature() {
    use super::icon::prepare_icon_with_viewport;

    let rgba = vec![255u8; 40 * 20 * 4];
    let img = DragImage::rgba(40, 20, &rgba).unwrap();
    assert!(prepare_icon(&img, [0.0, 0.0, 100.0, 50.0], (50.0, 25.0), 2.0).is_none());
    assert!(prepare_icon_with_viewport(&img, [0.0, 0.0, 100.0, 50.0], (50.0, 25.0), 1.5, true).is_none());
}

#[cfg(feature = "png")]
#[test]
fn prepare_icon_with_viewport_uses_destination_for_fractional_scales_and_keeps_integer_scale() {
    use super::icon::prepare_icon_with_viewport;

    let rgba = vec![255u8; 60 * 30 * 4];
    let img = DragImage::rgba(60, 30, &rgba).unwrap();

    // At 1.5x fractional scale with viewporter: 60x30 buffer -> 40x20 logical viewport destination.
    let frac = prepare_icon_with_viewport(&img, [0.0, 0.0, 100.0, 50.0], (50.0, 25.0), 1.5, true).unwrap();
    assert_eq!(frac.buffer_scale, 1);
    assert_eq!(frac.viewport_size, Some((40, 20)));
    assert_eq!(frac.offset, (-20, -10));

    // Without viewporter, falls back to integer buffer_scale 1 and no viewport.
    let no_vp = prepare_icon_with_viewport(&img, [0.0, 0.0, 100.0, 50.0], (50.0, 25.0), 1.5, false).unwrap();
    assert_eq!(no_vp.buffer_scale, 1);
    assert_eq!(no_vp.viewport_size, None);

    // At clean integer 2x scale (60x30 divisible by 2), integer buffer_scale=2 suffices without viewport.
    let int2 = prepare_icon_with_viewport(&img, [0.0, 0.0, 100.0, 50.0], (50.0, 25.0), 2.0, true).unwrap();
    assert_eq!(int2.buffer_scale, 2);
    assert_eq!(int2.viewport_size, None);
    assert_eq!(int2.offset, (-15, -8));
}

#[cfg(feature = "png")]
#[test]
fn prepare_icon_with_viewport_scale_matrix_covers_natural_explicit_odd_and_element_sizes() {
    use super::icon::prepare_icon_with_viewport;

    let rect = [10.0, 5.0, 100.0, 50.0];
    let press = (50.0, 25.0);

    // 1. Natural 60x30 PNG across 1x, 1.5x, 2x, 3x.
    let nat_px = vec![255u8; 60 * 30 * 4];
    let nat = DragImage::rgba(60, 30, &nat_px).unwrap();
    for (scale, exp_scale, exp_vp) in [
        (1.0, 1, None),
        (1.5, 1, Some((40, 20))),
        (2.0, 2, None),
        (3.0, 3, None),
    ] {
        let with_vp = prepare_icon_with_viewport(&nat, rect, press, scale, true).unwrap();
        assert_eq!((with_vp.buffer_scale, with_vp.viewport_size), (exp_scale, exp_vp), "nat@{scale}x+vp");
        let no_vp = prepare_icon_with_viewport(&nat, rect, press, scale, false).unwrap();
        assert_eq!((no_vp.buffer_scale, no_vp.viewport_size), (exp_scale, None), "nat@{scale}x-vp");
    }

    // 2. 48x60 px with explicit .size(24.0, 30.0): matches 2x natively; needs viewport at 1x, 1.5x, 3x.
    let rect_px = vec![255u8; 48 * 60 * 4];
    let sized_half = DragImage::rgba(48, 60, &rect_px).unwrap().size(24.0, 30.0);
    for (scale, exp_scale, exp_vp) in [
        (1.0, 1, Some((24, 30))),
        (1.5, 1, Some((24, 30))),
        (2.0, 2, None),
        (3.0, 3, Some((24, 30))),
    ] {
        let with_vp = prepare_icon_with_viewport(&sized_half, rect, press, scale, true).unwrap();
        assert_eq!((with_vp.buffer_scale, with_vp.viewport_size), (exp_scale, exp_vp), "24x30@{scale}x+vp");
        let no_vp = prepare_icon_with_viewport(&sized_half, rect, press, scale, false).unwrap();
        assert_eq!((no_vp.buffer_scale, no_vp.viewport_size), (exp_scale, None), "24x30@{scale}x-vp");
    }

    // 3. 48x60 px with explicit .size(48.0, 60.0): matches 1x/1.5x natively; needs viewport at 2x and 3x.
    let sized_full = DragImage::rgba(48, 60, &rect_px).unwrap().size(48.0, 60.0);
    for (scale, exp_scale, exp_vp) in [
        (1.0, 1, None),
        (1.5, 1, None),
        (2.0, 2, Some((48, 60))),
        (3.0, 3, Some((48, 60))),
    ] {
        let with_vp = prepare_icon_with_viewport(&sized_full, rect, press, scale, true).unwrap();
        assert_eq!((with_vp.buffer_scale, with_vp.viewport_size), (exp_scale, exp_vp), "48x60@{scale}x+vp");
        let no_vp = prepare_icon_with_viewport(&sized_full, rect, press, scale, false).unwrap();
        assert_eq!((no_vp.buffer_scale, no_vp.viewport_size), (exp_scale, None), "48x60@{scale}x-vp");
    }

    // 4. Odd-pixel 301x185 px @ 2.0x: indivisible by 2, so viewporter scales to 151x93 logical.
    let odd_px = vec![255u8; 301 * 185 * 4];
    let odd = DragImage::rgba(301, 185, &odd_px).unwrap();
    let odd_vp = prepare_icon_with_viewport(&odd, rect, press, 2.0, true).unwrap();
    assert_eq!((odd_vp.buffer_scale, odd_vp.viewport_size), (1, Some((151, 93))));
    let odd_no_vp = prepare_icon_with_viewport(&odd, rect, press, 2.0, false).unwrap();
    assert_eq!((odd_no_vp.buffer_scale, odd_no_vp.viewport_size), (1, None));

    // 5. 40x20 px .over_element() targeting rect 100x50 across all scales.
    let over_px = vec![255u8; 40 * 20 * 4];
    let over = DragImage::rgba(40, 20, &over_px).unwrap().over_element();
    for (scale, exp_scale) in [(1.0, 1), (1.5, 1), (2.0, 2), (3.0, 1)] {
        let with_vp = prepare_icon_with_viewport(&over, rect, press, scale, true).unwrap();
        assert_eq!((with_vp.buffer_scale, with_vp.viewport_size), (exp_scale, Some((100, 50))), "over@{scale}x+vp");
        let no_vp = prepare_icon_with_viewport(&over, rect, press, scale, false).unwrap();
        assert_eq!((no_vp.buffer_scale, no_vp.viewport_size), (exp_scale, None), "over@{scale}x-vp");
    }
}

#[cfg(feature = "png")]
#[test]
fn prepare_icon_with_viewport_rejects_non_finite_or_non_positive_sizes() {
    use super::icon::prepare_icon_with_viewport;

    let base = DragImage::rgba(8, 8, &[255u8; 8 * 8 * 4]).unwrap();
    let rect = [10.0, 5.0, 100.0, 50.0];
    let press = (30.0, 20.0);

    for (w, h) in [
        (0.0, 20.0),
        (20.0, 0.0),
        (-10.0, 20.0),
        (20.0, -10.0),
        (f32::NAN, 20.0),
        (20.0, f32::NAN),
        (f32::INFINITY, 20.0),
        (20.0, f32::NEG_INFINITY),
    ] {
        for img in [base.clone().size(w, h), base.clone().size(w, h).over_element()] {
            for has_vp in [false, true] {
                assert!(
                    prepare_icon_with_viewport(&img, rect, press, 2.0, has_vp).is_none(),
                    "size ({w}, {h}) has_vp={has_vp} must be rejected",
                );
            }
        }
    }

    // Non-finite press or element frame bounds must also return None.
    assert!(prepare_icon_with_viewport(&base, rect, (f32::NAN, 10.0), 2.0, true).is_none());
    assert!(prepare_icon_with_viewport(&base, rect, (10.0, f32::INFINITY), 2.0, true).is_none());
    let over = base.over_element();
    assert!(prepare_icon_with_viewport(&over, [f32::NAN, 5.0, 100.0, 50.0], press, 2.0, true).is_none());
    assert!(prepare_icon_with_viewport(&over, [10.0, 5.0, f32::INFINITY, 50.0], press, 2.0, true).is_none());
}

#[cfg(feature = "png")]
#[test]
fn prepare_icon_clamps_extreme_hotspot_and_press_deltas_without_negation_overflow() {
    use super::icon::{negate_hotspot_coord, prepare_icon_with_viewport};

    let base = DragImage::rgba(8, 8, &[255u8; 8 * 8 * 4]).unwrap();
    let rect = [0.0, 0.0, 16.0, 16.0];
    let press = (0.0, 0.0);

    // Explicit `i32::MIN` previously saturated to `i32::MIN` and overflowed on `-hx`.
    let min_hot = base.clone().hotspot(i32::MIN as f32, i32::MAX as f32);
    let p_min = prepare_icon(&min_hot, rect, press, 1.0).unwrap();
    assert_eq!(p_min.offset, (i32::MAX, i32::MIN + 1));

    // Reversed extremes and finite `f32` limits clamp symmetrically when `frame` remains finite.
    let rev_hot = base.clone().hotspot(i32::MAX as f32, i32::MIN as f32);
    assert_eq!(prepare_icon(&rev_hot, rect, press, 1.0).unwrap().offset, (i32::MIN + 1, i32::MAX));

    let ext_hot = base.clone().hotspot(f32::MIN, f32::MAX);
    let p_ext = prepare_icon_with_viewport(&ext_hot, rect, press, 1.0, true).unwrap();
    assert_eq!(p_ext.offset, (i32::MAX, i32::MIN + 1));

    // Extreme `press - frame` deltas are subtracted in `f64` so neither `i32` negation nor `f32`
    // subtraction overflows.
    let over = base.over_element();
    let p_delta =
        prepare_icon(&over, [2.0e9_f32, -2.0e9_f32, 16.0, 16.0], (-2.0e9_f32, 2.0e9_f32), 1.0)
            .unwrap();
    assert_eq!(p_delta.offset, (i32::MAX, i32::MIN + 1));

    let p_f32_ovf =
        prepare_icon(&over, [f32::MAX, f32::MIN, 16.0, 16.0], (f32::MIN, f32::MAX), 1.0).unwrap();
    assert_eq!(p_f32_ovf.offset, (i32::MAX, i32::MIN + 1));

    // Non-finite hotspot coordinates are rejected.
    assert_eq!(negate_hotspot_coord(f64::NAN), None);
    assert_eq!(negate_hotspot_coord(f64::INFINITY), None);
    assert_eq!(negate_hotspot_coord(f64::NEG_INFINITY), None);
}

#[cfg(all(feature = "png", unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wire_mock {
    use std::collections::HashSet;
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    use rune_wayland::globals::{GlobalListContents, registry_queue_init};
    use rune_wayland::protocol::wl_buffer::{self, WlBuffer};
    use rune_wayland::protocol::wl_compositor::{self, WlCompositor};
    use rune_wayland::protocol::wl_registry::{self, WlRegistry};
    use rune_wayland::protocol::wl_shm::{self, WlShm};
    use rune_wayland::protocol::wl_shm_pool::{self, WlShmPool};
    use rune_wayland::protocol::wl_surface::{self, WlSurface};
    use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
    use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
    use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;

    use super::super::icon::{PreparedIcon, prepare_icon_with_viewport};
    use super::super::wire::DragSourceWire;
    use crate::drag_out::DragImage;
    use crate::platform::wayland::drop::watch::has_viewporter_global;
    use crate::platform::wayland::wire_test_support::{
        push_str, push_u32, send_done, send_msg, u32_at,
    };

    struct MockState;
    impl Dispatch<WlRegistry, GlobalListContents> for MockState {
        fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlCompositor, ()> for MockState {
        fn event(_: &mut Self, _: &WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlShm, ()> for MockState {
        fn event(_: &mut Self, _: &WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlShmPool, ()> for MockState {
        fn event(_: &mut Self, _: &WlShmPool, _: wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlBuffer, ()> for MockState {
        fn event(_: &mut Self, _: &WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlSurface, ()> for MockState {
        fn event(_: &mut Self, _: &WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WpViewporter, ()> for MockState {
        fn event(_: &mut Self, _: &WpViewporter, _: <WpViewporter as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WpViewport, ()> for MockState {
        fn event(_: &mut Self, _: &WpViewport, _: <WpViewport as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    #[derive(Debug, PartialEq, Eq)]
    enum IconWireOp {
        GetViewport,
        SetDestination(i32, i32),
        DestroyViewporter,
        DestroyViewport,
        SetBufferScale(i32),
        Damage(i32, i32, i32, i32),
        DamageBuffer(i32, i32, i32, i32),
        Commit,
        DestroySurface,
    }

    fn i32_at(buf: &[u8], off: usize) -> i32 {
        i32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }

    fn run_wire_case(
        compositor_ver: u32,
        with_viewporter: bool,
        icon: &PreparedIcon,
    ) -> std::io::Result<(bool, Vec<IconWireOp>)> {
        let (client, mut server) = UnixStream::pair()?;
        let server_thread = std::thread::spawn(move || {
            let mut ops = Vec::new();
            let mut registries = HashSet::new();
            let mut compositors = HashSet::new();
            let mut viewporters = HashSet::new();
            let mut viewports = HashSet::new();
            let mut surfaces = HashSet::new();
            let mut header = [0u8; 8];
            while server.read_exact(&mut header).is_ok() {
                let sender = u32_at(&header, 0);
                let w1 = u32_at(&header, 4);
                let (size, opcode) = ((w1 >> 16) as usize, (w1 & 0xffff) as u16);
                if size < 8 {
                    break;
                }
                let mut payload = vec![0u8; size - 8];
                if server.read_exact(&mut payload).is_err() {
                    break;
                }
                if sender == 1 && opcode == 1 && payload.len() >= 4 {
                    let reg = u32_at(&payload, 0);
                    registries.insert(reg);
                    let mut globals = vec![(1u32, "wl_compositor", compositor_ver), (2, "wl_shm", 1)];
                    if with_viewporter {
                        globals.push((3, "wp_viewporter", 1));
                    }
                    for (name, iface, ver) in globals {
                        let mut p = Vec::new();
                        push_u32(&mut p, name);
                        push_str(&mut p, iface);
                        push_u32(&mut p, ver);
                        send_msg(&mut server, reg, 0, &p).ok();
                    }
                } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                    send_done(&mut server, u32_at(&payload, 0), 0).ok();
                } else if registries.contains(&sender) && opcode == 0 && payload.len() >= 8 {
                    let name = u32_at(&payload, 0);
                    let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                    if payload.len() >= off + 4 {
                        let id = u32_at(&payload, off);
                        match name {
                            1 => { compositors.insert(id); }
                            3 => { viewporters.insert(id); }
                            _ => {}
                        }
                    }
                } else if compositors.contains(&sender) && opcode == 0 && payload.len() >= 4 {
                    surfaces.insert(u32_at(&payload, 0));
                } else if viewporters.contains(&sender) {
                    match opcode {
                        0 => ops.push(IconWireOp::DestroyViewporter),
                        1 if payload.len() >= 8 => {
                            viewports.insert(u32_at(&payload, 0));
                            ops.push(IconWireOp::GetViewport);
                        }
                        _ => {}
                    }
                } else if viewports.contains(&sender) {
                    match opcode {
                        0 => ops.push(IconWireOp::DestroyViewport),
                        2 if payload.len() >= 8 => {
                            ops.push(IconWireOp::SetDestination(i32_at(&payload, 0), i32_at(&payload, 4)));
                        }
                        _ => {}
                    }
                } else if surfaces.contains(&sender) {
                    match opcode {
                        0 => ops.push(IconWireOp::DestroySurface),
                        2 if payload.len() >= 16 => ops.push(IconWireOp::Damage(
                            i32_at(&payload, 0),
                            i32_at(&payload, 4),
                            i32_at(&payload, 8),
                            i32_at(&payload, 12),
                        )),
                        6 => ops.push(IconWireOp::Commit),
                        8 if payload.len() >= 4 => ops.push(IconWireOp::SetBufferScale(i32_at(&payload, 0))),
                        9 if payload.len() >= 16 => ops.push(IconWireOp::DamageBuffer(
                            i32_at(&payload, 0),
                            i32_at(&payload, 4),
                            i32_at(&payload, 8),
                            i32_at(&payload, 12),
                        )),
                        _ => {}
                    }
                }
            }
            ops
        });

        let conn = Connection::from_socket(client).expect("socket connection");
        let (globals, mut queue) = registry_queue_init::<MockState>(&conn).expect("registry init");
        let has_vp = has_viewporter_global(&globals);
        let qh = queue.handle();
        let mut wire = DragSourceWire::new();
        let icon_surface = wire.build_icon(Some(&globals), &qh, icon).expect("icon surface");
        queue.flush().expect("flush build");
        drop(icon_surface);
        queue.roundtrip(&mut MockState).expect("roundtrip");
        drop((wire, globals, queue, conn));
        let ops = server_thread.join().expect("server thread");
        Ok((has_vp, ops))
    }

    #[test]
    fn wire_drag_icon_applies_viewport_fallback_and_v3_surface_damage() -> std::io::Result<()> {
        let rgba = vec![255u8; 48 * 60 * 4];
        let img = DragImage::rgba(48, 60, &rgba).unwrap().size(24.0, 30.0);
        let icon = prepare_icon_with_viewport(&img, [0.0, 0.0, 100.0, 50.0], (50.0, 25.0), 3.0, true).unwrap();
        assert_eq!((icon.buffer_scale, icon.viewport_size), (3, Some((24, 30))));

        // With wp_viewporter on wl_compositor v6: get_viewport + set_destination(24, 30) +
        // temporary viewporter.destroy, no set_buffer_scale, and viewport destroyed before surface.
        let (has_vp, ops) = run_wire_case(6, true, &icon)?;
        assert!(has_vp);
        assert!(ops.contains(&IconWireOp::GetViewport), "ops: {ops:?}");
        assert!(ops.contains(&IconWireOp::SetDestination(24, 30)), "ops: {ops:?}");
        assert!(ops.contains(&IconWireOp::DestroyViewporter), "ops: {ops:?}");
        assert!(ops.contains(&IconWireOp::DamageBuffer(0, 0, 48, 60)), "ops: {ops:?}");
        assert!(ops.contains(&IconWireOp::Commit), "ops: {ops:?}");
        assert!(!ops.iter().any(|op| matches!(op, IconWireOp::SetBufferScale(_))), "ops: {ops:?}");
        let vp_destroy = ops.iter().position(|op| *op == IconWireOp::DestroyViewport).expect("destroy viewport");
        let surf_destroy = ops.iter().position(|op| *op == IconWireOp::DestroySurface).expect("destroy surface");
        assert!(vp_destroy < surf_destroy, "wp_viewport must be destroyed before wl_surface: {ops:?}");

        // Without wp_viewporter: falls back to integer set_buffer_scale(3) with zero viewport calls.
        let (has_vp_no, ops_no) = run_wire_case(6, false, &icon)?;
        assert!(!has_vp_no);
        assert!(!ops_no.contains(&IconWireOp::GetViewport), "ops: {ops_no:?}");
        assert!(!ops_no.contains(&IconWireOp::DestroyViewporter), "ops: {ops_no:?}");
        assert!(ops_no.contains(&IconWireOp::SetBufferScale(3)), "ops: {ops_no:?}");
        assert!(ops_no.contains(&IconWireOp::Commit), "ops: {ops_no:?}");

        // At wl_compositor v3 with wp_viewporter: uses surface-unit wl_surface.damage(0, 0, dst_w, dst_h).
        let (has_vp_v3, ops_v3) = run_wire_case(3, true, &icon)?;
        assert!(has_vp_v3);
        assert!(ops_v3.contains(&IconWireOp::SetDestination(24, 30)), "ops: {ops_v3:?}");
        assert!(ops_v3.contains(&IconWireOp::Damage(0, 0, 24, 30)), "ops: {ops_v3:?}");
        assert!(!ops_v3.iter().any(|op| matches!(op, IconWireOp::DamageBuffer(..))), "ops: {ops_v3:?}");
        assert!(!ops_v3.iter().any(|op| matches!(op, IconWireOp::SetBufferScale(_))), "ops: {ops_v3:?}");

        Ok(())
    }

    #[test]
    fn wire_drag_icon_uses_viewport_on_compositor_v2_when_buffer_scale_unavailable()
    -> std::io::Result<()> {
        let rgba = vec![255u8; 48 * 60 * 4];
        let img = DragImage::rgba(48, 60, &rgba).unwrap().size(24.0, 30.0);
        let icon = prepare_icon_with_viewport(&img, [0.0, 0.0, 100.0, 50.0], (50.0, 25.0), 2.0, true).unwrap();
        // On wl_compositor v3+, 48x60 @ 2x matches 24x30 via buffer_scale=2 without a viewport.
        assert_eq!((icon.buffer_scale, icon.logical_size, icon.viewport_size), (2, (24, 30), None));
        assert_eq!(icon.viewport_destination(3), None);
        assert_eq!(icon.viewport_destination(2), Some((24, 30)));

        // On wl_compositor v2 (no set_buffer_scale) with wp_viewporter v1: must bind wp_viewporter,
        // call set_destination(24, 30) and surface-unit damage(0, 0, 24, 30), and emit zero set_buffer_scale.
        let (has_vp, ops) = run_wire_case(2, true, &icon)?;
        assert!(has_vp);
        assert!(ops.contains(&IconWireOp::GetViewport), "ops: {ops:?}");
        assert!(ops.contains(&IconWireOp::SetDestination(24, 30)), "ops: {ops:?}");
        assert!(ops.contains(&IconWireOp::DestroyViewporter), "ops: {ops:?}");
        assert!(ops.contains(&IconWireOp::Damage(0, 0, 24, 30)), "ops: {ops:?}");
        assert!(ops.contains(&IconWireOp::Commit), "ops: {ops:?}");
        assert!(!ops.iter().any(|op| matches!(op, IconWireOp::SetBufferScale(_))), "ops: {ops:?}");
        assert!(!ops.iter().any(|op| matches!(op, IconWireOp::DamageBuffer(..))), "ops: {ops:?}");
        let vp_destroy = ops.iter().position(|op| *op == IconWireOp::DestroyViewport).expect("destroy viewport");
        let surf_destroy = ops.iter().position(|op| *op == IconWireOp::DestroySurface).expect("destroy surface");
        assert!(vp_destroy < surf_destroy, "wp_viewport must be destroyed before wl_surface: {ops:?}");

        Ok(())
    }
}
