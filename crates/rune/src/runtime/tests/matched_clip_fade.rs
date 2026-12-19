use super::*;
use crate::render::{Instance, cpu_boot, unpack_fade};
use crate::{Color, ScrollFade, ScrollSpec};

const PIC_COLOR: Color = Color { r: 0.9, g: 0.2, b: 0.4, a: 1.0 };

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Open,
    Grid0,
    Grid1,
    List,
    Turned,
}

struct SoftGalleryApp {
    place: Place,
    in_place: bool,
    linear_grid: bool,
}

impl Default for SoftGalleryApp {
    fn default() -> Self {
        Self { place: Place::Grid0, in_place: false, linear_grid: false }
    }
}

fn soft_gallery_view(s: &SoftGalleryApp, _: &mut Cx<SoftGalleryApp>) -> El {
    let make_pic = |key: &'static str, w: f32, h: f32| {
        let mut e = el().key(key).matched("pic").size(w, h).fill(PIC_COLOR);
        if s.in_place {
            e = e.matched_in_place();
        }
        e
    };

    let cell0 = el().key("cell-0").size(80.0, 80.0);
    let cell0 = if s.place == Place::Grid0 { cell0.child(make_pic("pic-0", 80.0, 80.0)) } else { cell0 };
    let cell1 = el().key("cell-1").size(80.0, 80.0);
    let cell1 = if s.place == Place::Grid1 { cell1.child(make_pic("pic-1", 80.0, 80.0)) } else { cell1 };

    let content = col()
        .key("grid-content")
        .w_full()
        .child(el().w_full().h(120.0))
        .child(crate::el::row().key("grid-row").w_full().h(80.0).child(cell0).child(cell1))
        .child(el().w_full().h(400.0));

    let grid = col()
        .key("grid")
        .absolute(60.0, 60.0)
        .size(340.0, 240.0)
        .scroll(ScrollSpec { stick_bottom: false });
    let grid = if s.linear_grid {
        grid.clip_fade_linear(16.0, 16.0, 16.0, 16.0)
    } else {
        grid.clip_fade(16.0, 16.0, 16.0, 16.0)
    }
    .child(content);

    let list_row = el().key("list-row").size(40.0, 40.0);
    let list_row = if s.place == Place::List { list_row.child(make_pic("pic-list", 40.0, 40.0)) } else { list_row };
    let list_content = col()
        .key("list-content")
        .w_full()
        .child(list_row)
        .child(el().w_full().h(400.0));
    let list = col()
        .key("list")
        .absolute(0.0, 60.0)
        .size(60.0, 240.0)
        .clip_fade(8.0, 8.0, 8.0, 8.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list_content);

    let mut root = el().key("root").size(400.0, 300.0).child(list).child(grid);
    if s.place == Place::Turned {
        let turned = col()
            .key("turned")
            .absolute(60.0, 60.0)
            .size(160.0, 160.0)
            .rotate(0.3)
            .clip_fade(16.0, 16.0, 16.0, 16.0)
            .child(make_pic("pic-turned", 80.0, 80.0));
        root = root.child(turned);
    }
    if s.place == Place::Open {
        root = root.child(make_pic("pic-open", 400.0, 300.0).absolute(0.0, 0.0));
    }
    root
}

fn approx_color(inst: &Instance, c: Color) -> bool {
    let want = c.premul_srgb(1.0);
    let a = inst.fill[3].max(1e-4);
    (inst.fill[0] / a - want[0]).abs() < 0.05
        && (inst.fill[1] / a - want[1]).abs() < 0.05
        && (inst.fill[2] / a - want[2]).abs() < 0.05
}

fn resolve_spatial<S: 'static>(rt: &Runtime<S>, mut inst: Instance) -> Instance {
    let sid = inst.spatial_id();
    if let Some(sn) = (sid != 0).then(|| rt.spatial_nodes().get(usize::from(sid))).flatten() {
        inst.translate(sn.offset[0], sn.offset[1]);
        inst.clip = [
            inst.clip[0].max(sn.clip[0]),
            inst.clip[1].max(sn.clip[1]),
            inst.clip[2].min(sn.clip[2]),
            inst.clip[3].min(sn.clip[3]),
        ];
        if inst.fade == [0; 4] { inst.fade = sn.fade; }
    }
    inst
}

fn pic_instance(rt: &Runtime<SoftGalleryApp>) -> Instance {
    let inst = *rt.instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(q, PIC_COLOR))
        .expect("picture quad emitted");
    resolve_spatial(rt, inst)
}

fn fade_widths_and_origins_pt(inst: &Instance, scale: f32) -> ([f32; 4], [f32; 4]) {
    let (widths_px, offsets) = unpack_fade(inst.fade);
    let widths_pt = widths_px.map(|w| w.abs() / scale);
    let origins_pt = [
        (inst.clip[0] - offsets[0] * widths_px[0].abs()) / scale,
        (inst.clip[1] - offsets[1] * widths_px[1].abs()) / scale,
        (inst.clip[2] + offsets[2] * widths_px[2].abs()) / scale,
        (inst.clip[3] + offsets[3] * widths_px[3].abs()) / scale,
    ];
    (widths_pt, origins_pt)
}

fn scroll_grid_instant(rt: &mut Runtime<SoftGalleryApp>, y: f32) {
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to("grid", 0.0, y);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(0.5);
}

fn resting_grid_pic(scale: f32, linear_grid: bool) -> Instance {
    let mut rt = Runtime::new(
        SoftGalleryApp { place: Place::Grid0, linear_grid, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, scale),
    );
    rt.frame(0.0);
    scroll_grid_instant(&mut rt, 110.0);
    pic_instance(&rt)
}

#[test]
fn flight_out_of_soft_edged_grid_keeps_source_fade_on_frame_1_and_fades_monotonically_to_zero() {
    for scale in [1.0f32, 2.0] {
        let mut rt = Runtime::new(
            SoftGalleryApp { place: Place::Grid0, ..Default::default() },
            soft_gallery_view,
            (400.0, 300.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        scroll_grid_instant(&mut rt, 110.0);

        let rest = pic_instance(&rt);
        let (rest_w, rest_o) = fade_widths_and_origins_pt(&rest, scale);
        assert_eq!(rest_w, [16.0; 4], "scale={scale}: resting grid fade must be 16 pt");
        assert_eq!(rest_o, [60.0, 60.0, 400.0, 300.0]);

        rt.update(|s, _| s.place = Place::Open);
        rt.frame(1.0 / 60.0);
        assert!(!rt.motion.flying.is_empty(), "scale={scale}: opening flight must be airborne");

        let first = pic_instance(&rt);
        let (first_w, first_o) = fade_widths_and_origins_pt(&first, scale);
        let grid_edges = [60.0, 60.0, 400.0, 300.0];
        for e in 0..4 {
            assert!(
                first_w[e] >= 14.0,
                "scale={scale} edge={e}: frame 1 fade width {} < 14 pt (clip={:?})",
                first_w[e],
                first.clip,
            );
            assert!(
                (first_o[e] - grid_edges[e]).abs() <= 2.0,
                "scale={scale} edge={e}: frame 1 fade origin {} not within 2 pt of {}",
                first_o[e],
                grid_edges[e],
            );
        }

        let mut prev_w = first_w;
        for f in 2..=240 {
            rt.frame(1.0 / 60.0);
            let inst = pic_instance(&rt);
            let (cur_w, _) = fade_widths_and_origins_pt(&inst, scale);
            for e in 0..4 {
                assert!(
                    cur_w[e] <= prev_w[e] + 0.05,
                    "scale={scale} frame={f} edge={e}: fade width grew from {} to {}",
                    prev_w[e],
                    cur_w[e],
                );
            }
            prev_w = cur_w;
            if rt.motion.flying.is_empty() {
                break;
            }
        }
        assert!(rt.motion.flying.is_empty(), "scale={scale}: opening flight must land");
        let landed = pic_instance(&rt);
        assert_eq!(landed.clip, NO_CLIP);
        assert_eq!(fade_widths_and_origins_pt(&landed, scale).0, [0.0; 4]);
    }
}

#[test]
fn flight_into_shared_right_bottom_soft_edges_starts_near_zero_and_lands_bitwise_exact() {
    for scale in [1.0f32, 2.0] {
        let rest = resting_grid_pic(scale, false);
        let mut rt = Runtime::new(
            SoftGalleryApp { place: Place::Open, ..Default::default() },
            soft_gallery_view,
            (400.0, 300.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        scroll_grid_instant(&mut rt, 110.0);

        rt.update(|s, _| s.place = Place::Grid0);
        rt.frame(1.0 / 60.0);
        assert!(!rt.motion.flying.is_empty(), "scale={scale}: closing flight must be airborne");

        let first = pic_instance(&rt);
        let (first_w, _) = fade_widths_and_origins_pt(&first, scale);
        for e in 0..4 {
            assert!(
                first_w[e] <= 2.0,
                "scale={scale} edge={e}: frame 1 fade width {} > 2 pt (shared right/bottom must not pop)",
                first_w[e],
            );
        }

        let mut prev_w = first_w;
        for f in 2..=240 {
            rt.frame(1.0 / 60.0);
            let inst = pic_instance(&rt);
            let (cur_w, _) = fade_widths_and_origins_pt(&inst, scale);
            for e in 0..4 {
                assert!(
                    cur_w[e] >= prev_w[e] - 0.05,
                    "scale={scale} frame={f} edge={e}: fade width shrank from {} to {}",
                    prev_w[e],
                    cur_w[e],
                );
            }
            prev_w = cur_w;
            if rt.motion.flying.is_empty() {
                break;
            }
        }
        assert!(rt.motion.flying.is_empty(), "scale={scale}: closing flight must land");
        let landed = pic_instance(&rt);
        assert_eq!(landed.fade, rest.fade, "scale={scale}: landed fade must equal rest bitwise");
        assert_eq!(landed.clip, rest.clip, "scale={scale}: landed clip must equal rest bitwise");
    }
}

#[test]
fn flight_between_two_different_soft_edges_blends_monotonically_from_8_to_16() {
    let rest = resting_grid_pic(1.0, false);
    let mut rt = Runtime::new(
        SoftGalleryApp { place: Place::List, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    scroll_grid_instant(&mut rt, 110.0);
    assert_eq!(fade_widths_and_origins_pt(&pic_instance(&rt), 1.0).0, [8.0; 4]);

    rt.update(|s, _| s.place = Place::Grid0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty());

    let first = pic_instance(&rt);
    let (first_w, _) = fade_widths_and_origins_pt(&first, 1.0);
    for e in 0..4 {
        assert!(
            (7.0..=9.0).contains(&first_w[e]),
            "edge={e}: frame 1 fade width {} not in 7..=9 pt",
            first_w[e],
        );
    }

    let mut prev_w = first_w;
    for f in 2..=240 {
        rt.frame(1.0 / 60.0);
        let inst = pic_instance(&rt);
        let (cur_w, _) = fade_widths_and_origins_pt(&inst, 1.0);
        for e in 0..4 {
            assert!(
                cur_w[e] >= prev_w[e] - 0.05 && cur_w[e] <= 16.05,
                "frame={f} edge={e}: width must move monotonically 8->16 (prev={}, cur={})",
                prev_w[e],
                cur_w[e],
            );
        }
        prev_w = cur_w;
        if rt.motion.flying.is_empty() {
            break;
        }
    }
    assert!(rt.motion.flying.is_empty());
    let landed = pic_instance(&rt);
    assert_eq!(landed.fade, rest.fade);
    assert_eq!(landed.clip, rest.clip);
}

#[test]
fn mid_flight_rematch_continues_clip_and_fade_without_step() {
    let mut rt = Runtime::new(
        SoftGalleryApp { place: Place::Open, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    scroll_grid_instant(&mut rt, 110.0);

    rt.update(|s, _| s.place = Place::Grid0);
    for _ in 0..12 {
        rt.frame(1.0 / 120.0);
    }
    assert!(!rt.motion.flying.is_empty());
    let before = pic_instance(&rt);
    let (before_w, _) = fade_widths_and_origins_pt(&before, 1.0);
    assert!(
        before_w.iter().all(|&w| w > 2.0 && w < 14.0),
        "expected mid-flight fade at frame 12 (120 Hz), got {before_w:?}",
    );

    rt.update(|s, _| s.place = Place::Open);
    rt.frame(1.0 / 120.0);
    assert!(!rt.motion.flying.is_empty());
    let after = pic_instance(&rt);
    let (after_w, _) = fade_widths_and_origins_pt(&after, 1.0);
    for e in 0..4 {
        assert!(
            (after_w[e] - before_w[e]).abs() <= 0.5,
            "edge={e}: re-match stepped fade width from {} to {}",
            before_w[e],
            after_w[e],
        );
        assert!(
            (after.clip[e] - before.clip[e]).abs() <= 0.5,
            "edge={e}: re-match stepped clip from {} to {}",
            before.clip[e],
            after.clip[e],
        );
    }

    for _ in 0..240 {
        rt.frame(1.0 / 60.0);
        if rt.motion.flying.is_empty() {
            break;
        }
    }
    assert!(rt.motion.flying.is_empty());
    let landed = pic_instance(&rt);
    assert_eq!(landed.clip, NO_CLIP);
    assert_eq!(fade_widths_and_origins_pt(&landed, 1.0).0, [0.0; 4]);
}

#[test]
fn same_viewport_invariance_opt_outs_reduce_motion_and_turned_parent() {
    // 1. Flight between two cells of the same soft-edged grid keeps exact clip & fade every frame.
    let mut rt = Runtime::new(
        SoftGalleryApp { place: Place::Grid0, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    scroll_grid_instant(&mut rt, 110.0);
    let rest = pic_instance(&rt);

    rt.update(|s, _| s.place = Place::Grid1);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty());
    for f in 1..=240 {
        let inst = pic_instance(&rt);
        assert_eq!(inst.clip, rest.clip, "frame {f}: same-viewport clip changed");
        assert_eq!(inst.fade, rest.fade, "frame {f}: same-viewport fade changed");
        if rt.motion.flying.is_empty() {
            break;
        }
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.motion.flying.is_empty());

    // 2. El::matched_in_place keeps destination clip & fade from frame 1.
    let mut rt_ip = Runtime::new(
        SoftGalleryApp { place: Place::Open, in_place: true, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_ip.frame(0.0);
    scroll_grid_instant(&mut rt_ip, 110.0);
    rt_ip.update(|s, _| s.place = Place::Grid0);
    rt_ip.frame(1.0 / 60.0);
    assert!(!rt_ip.motion.flying.is_empty());
    let ip_inst = pic_instance(&rt_ip);
    assert_eq!(ip_inst.clip, rest.clip);
    assert_eq!(ip_inst.fade, rest.fade);

    // 3. Tx::unclipped_flights stays unclipped and unfaded mid-flight and lands exact.
    let mut rt_uc = Runtime::new(
        SoftGalleryApp { place: Place::Open, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_uc.frame(0.0);
    scroll_grid_instant(&mut rt_uc, 110.0);
    rt_uc.update(|s, tx| {
        s.place = Place::Grid0;
        tx.unclipped_flights();
    });
    rt_uc.frame(1.0 / 60.0);
    assert!(!rt_uc.motion.flying.is_empty());
    let uc_inst = pic_instance(&rt_uc);
    assert_eq!(uc_inst.clip, NO_CLIP);
    assert_eq!(uc_inst.fade, [0; 4]);
    for _ in 0..240 {
        rt_uc.frame(1.0 / 60.0);
        if rt_uc.motion.flying.is_empty() {
            break;
        }
    }
    assert!(rt_uc.motion.flying.is_empty());
    assert_eq!(pic_instance(&rt_uc).clip, rest.clip);
    assert_eq!(pic_instance(&rt_uc).fade, rest.fade);

    // 4. Reduce Motion does not start a matched flight.
    let mut rt_rm = Runtime::new(
        SoftGalleryApp { place: Place::Grid0, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_rm.set_system_reduced_motion(true);
    rt_rm.frame(0.0);
    scroll_grid_instant(&mut rt_rm, 110.0);
    rt_rm.update(|s, _| s.place = Place::Open);
    rt_rm.frame(1.0 / 60.0);
    assert!(rt_rm.motion.flying.is_empty());

    // 5. Departing a turned parent starts hard (its fade lived in the turned parent's space).
    let mut rt_turn = Runtime::new(
        SoftGalleryApp { place: Place::Turned, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_turn.frame(0.0);
    rt_turn.update(|s, _| s.place = Place::Open);
    rt_turn.frame(1.0 / 60.0);
    assert!(!rt_turn.motion.flying.is_empty());
    let turn_inst = pic_instance(&rt_turn);
    assert_eq!(fade_widths_and_origins_pt(&turn_inst, 1.0).0, [0.0; 4]);

    // 6. Linear destination fade preserves linear ramp sign while blending from smooth source.
    let rest_lin = resting_grid_pic(1.0, true);
    let mut rt_lin = Runtime::new(
        SoftGalleryApp { place: Place::List, linear_grid: true, ..Default::default() },
        soft_gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_lin.frame(0.0);
    scroll_grid_instant(&mut rt_lin, 110.0);
    rt_lin.update(|s, _| s.place = Place::Grid0);
    rt_lin.frame(1.0 / 60.0);
    let (lin_w, _) = unpack_fade(pic_instance(&rt_lin).fade);
    assert!(lin_w.iter().all(|&w| w < -7.0 && w > -9.0), "expected linear widths in (-9, -7), got {lin_w:?}");
    for _ in 0..240 {
        rt_lin.frame(1.0 / 60.0);
        if rt_lin.motion.flying.is_empty() {
            break;
        }
    }
    assert_eq!(pic_instance(&rt_lin).fade, rest_lin.fade);
}

const STOP_SOURCE_STOPS: &[(f32, f32)] = &[(0.25, 0.0), (0.5, 0.05), (0.75, 0.95)];
const STOP_OTHER_STOPS: &[(f32, f32)] = &[(0.25, 0.90), (0.5, 0.95), (0.75, 0.98)];
const STOP_PIC_COLOR: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const STOP_OTHER_COLOR: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

struct StopFlightApp {
    in_source: bool,
    rematch_open: bool,
    mount_other_vp: bool,
}

fn stop_flight_view(s: &StopFlightApp, _: &mut Cx<StopFlightApp>) -> El {
    let mut root = el().key("root").size(400.0, 300.0);
    if s.in_source {
        let content = col()
            .key("stop-content")
            .w_full()
            .child(el().w_full().h(100.0))
            .child(
                el().key("pic-src")
                    .matched("stop-pic")
                    .size(280.0, 120.0)
                    .fill(STOP_PIC_COLOR),
            )
            .child(el().w_full().h(300.0));
        let vp = col()
            .key("stop-vp")
            .absolute(60.0, 60.0)
            .size(280.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(ScrollFade::feather(40.0).stops(STOP_SOURCE_STOPS))
            .child(content);
        root = root.child(vp);
    } else {
        if s.mount_other_vp {
            let other_vp = col()
                .key("other-vp")
                .transition(Transition::none())
                .absolute(0.0, 60.0)
                .size(80.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(ScrollFade::feather(40.0).stops(STOP_OTHER_STOPS))
                .child(
                    col().key("other-content")
                        .transition(Transition::none())
                        .w_full()
                        .child(el().w_full().h(360.0).fill(STOP_OTHER_COLOR).transition(Transition::none())),
                );
            root = root.child(other_vp);
        }
        let (key, x, y, w, h) = if s.rematch_open {
            ("pic-open-2", 120.0, 10.0, 260.0, 280.0)
        } else {
            ("pic-open", 100.0, 0.0, 300.0, 300.0)
        };
        root = root.child(
            el().key(key)
                .matched("stop-pic")
                .absolute(x, y)
                .size(w, h)
                .fill(STOP_PIC_COLOR),
        );
    }
    root
}

fn stop_rect_by_color(rt: &Runtime<StopFlightApp>, color: Color) -> Instance {
    let inst = *rt.instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(q, color))
        .expect("stop-faded rect emitted");
    resolve_spatial(rt, inst)
}

fn render_stop_frame(rt: &Runtime<StopFlightApp>, stops: [f32; 2]) -> Vec<u8> {
    let mut pixels = vec![0u8; 400 * 300 * 4];
    let scene = cpu_boot::Scene::new(
        &rt.instances,
        &rt.text.atlas,
        &rt.images,
        (400, 300),
        [0.0, 0.0, 0.0, 1.0],
    )
    .fade_stops(stops).spatial_nodes(rt.spatial_nodes());
    let mut target = cpu_boot::Target::new(&mut pixels, 400, 300);
    cpu_boot::paint(&scene, &mut target, 1).expect("CPU painter renders flight scene");
    pixels
}

fn pixel_chan(pixels: &[u8], x: usize, y: usize, bgra_chan: usize) -> u8 {
    pixels[(y * 400 + x) * 4 + bgra_chan]
}

fn start_stop_flight_runtime(mount_other_vp: bool) -> Runtime<StopFlightApp> {
    let mut rt = Runtime::new(
        StopFlightApp { in_source: true, rematch_open: false, mount_other_vp },
        stop_flight_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to("stop-vp", 0.0, 110.0);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(0.5);
    rt
}

fn land_stop_flight(rt: &mut Runtime<StopFlightApp>) {
    for _ in 0..240 {
        rt.frame(1.0 / 60.0);
        if rt.motion.flying.is_empty() {
            break;
        }
    }
    assert!(rt.motion.flying.is_empty(), "flight must land");
}

#[test]
fn flight_from_unmounting_explicit_stop_viewport_preserves_stop_curve_on_frame_1_and_releases_on_land() {
    let mut rt = start_stop_flight_runtime(false);

    let rest_stops = rt.fade_stops();
    assert_ne!(rest_stops, [0.0, 0.0], "resting explicit-stop viewport must populate fade_stops");
    let rest_inst = stop_rect_by_color(&rt, STOP_PIC_COLOR);
    assert_ne!(rest_inst.fade[2] & (0x80 << 8), 0, "resting top edge must carry explicit-stop bit");

    // Unmount the source explicit-stop viewport on the same commit that starts the flight.
    rt.update(|s, _| s.in_source = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty(), "opening flight must be airborne on frame 1");
    assert_eq!(rt.core().tree.fade_stops, [0.0, 0.0], "source viewport unmounted so tree-derived fade_stops reset");
    assert_eq!(rt.fade_stops(), rest_stops, "active flight must keep explicit-stop ramp curve alive");
    assert!(rt.instances.iter().all(|q| q.layer_fade_stops().is_none()), "single-curve frame needs no isolation layer");

    let first = stop_rect_by_color(&rt, STOP_PIC_COLOR);
    assert_ne!(first.fade[2] & (0x80 << 8), 0, "frame 1 top edge must keep explicit-stop bit");
    let (first_w, first_off) = unpack_fade(first.fade);
    assert!(first_w[1] >= 34.0, "frame 1 top fade width {} < 34 pt", first_w[1]);
    assert!(first_off[1] <= 0.02, "frame 1 top fade offset {} > 0.02", first_off[1]);

    // Verify CPU rasterized pixels on frame 1 follow the exact explicit stop curve rather than a
    // reset [0.0, 0.0] linear ramp.
    let y_q1 = (first.clip[1] + first_w[1] * 0.18).floor() as usize;
    let y_mid = (first.clip[1] + first_w[1] * 0.45).floor() as usize;
    let y_q3 = (first.clip[1] + first_w[1] * 0.80).floor() as usize;
    let frame = render_stop_frame(&rt, rt.fade_stops());
    let (r_q1, r_mid, r_q3) = (pixel_chan(&frame, 200, y_q1, 2), pixel_chan(&frame, 200, y_mid, 2), pixel_chan(&frame, 200, y_q3, 2));
    assert!(r_q1 <= 2, "frame 1 x~0.19 should stay near alpha 0.0 on stop curve, got red={r_q1}");
    assert!(r_mid <= 18, "frame 1 x~0.46 should stay near alpha 0.04 on stop curve, got red={r_mid}");
    assert!(r_q3 >= 240, "frame 1 x~0.81 should jump near alpha 0.96 on stop curve, got red={r_q3}");
    let reset_frame = render_stop_frame(&rt, [0.0, 0.0]);
    let r_mid_reset = pixel_chan(&reset_frame, 200, y_mid, 2);
    assert!(r_mid_reset >= 95, "sanity: reset [0.0, 0.0] stops fall back to linear ramp at x~0.46, got red={r_mid_reset}");

    // Mid-flight re-match after the source viewport is already gone continues preserving the curve.
    rt.update(|s, _| s.rematch_open = true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty(), "re-matched flight must remain airborne");
    assert_eq!(rt.core().tree.fade_stops, [0.0, 0.0]);
    assert_eq!(rt.fade_stops(), rest_stops, "mid-flight re-match must carry forward explicit fade_stops");

    // Landing releases the retained stop curve cleanly.
    land_stop_flight(&mut rt);
    assert_eq!(rt.fade_stops(), [0.0, 0.0], "landing must release retained explicit fade_stops");
    let landed = stop_rect_by_color(&rt, STOP_PIC_COLOR);
    assert_eq!(landed.clip, NO_CLIP);
    assert_eq!(landed.fade, [0; 4]);
}

#[test]
fn flight_from_unmounting_explicit_stop_viewport_isolates_stops_from_unrelated_viewport_in_same_frame() {
    let mut rt = start_stop_flight_runtime(true);

    let source_stops = rt.fade_stops();
    assert_ne!(source_stops, [0.0, 0.0], "resting explicit-stop viewport must populate fade_stops");

    // Unmount the source explicit-stop viewport and mount an unrelated viewport with different
    // stops on the same match commit; destination itself has no explicit stop fade.
    rt.update(|s, _| s.in_source = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty(), "opening flight must be airborne on frame 1");
    assert!(rt.core().tree.has_fade_stops, "unrelated stop viewport must populate tree.has_fade_stops");
    let other_stops = rt.core().tree.fade_stops;
    assert_ne!(other_stops, [0.0, 0.0]);
    assert_ne!(other_stops, source_stops, "unrelated viewport must carry a distinct stop curve");
    assert_eq!(rt.fade_stops(), other_stops, "frame-wide fade_stops must stay on the mounted viewport's curve");

    let flight_layer = *rt.instances.iter()
        .find(|q| q.layer_fade_stops() == Some(source_stops))
        .expect("airborne flight with distinct stops must isolate onto a per-layer fade_stops scope");
    assert_ne!(flight_layer.fade[2] & (0x80 << 8), 0, "flight layer top edge must keep explicit-stop bit");
    let (first_w, first_off) = unpack_fade(flight_layer.fade);
    assert!(first_w[1] >= 34.0, "frame 1 top fade width {} < 34 pt", first_w[1]);
    assert!(first_off[1] <= 0.02, "frame 1 top fade offset {} > 0.02", first_off[1]);
    let inner_red = stop_rect_by_color(&rt, STOP_PIC_COLOR);
    assert_eq!(inner_red.fade, [0; 4], "isolated flight child must not double-apply stop fade");

    let other_green = stop_rect_by_color(&rt, STOP_OTHER_COLOR);
    assert_ne!(other_green.fade[2] & (0x80 << 24), 0, "unrelated viewport bottom edge must carry explicit-stop bit");
    let (other_w, other_off) = unpack_fade(other_green.fade);
    assert!(other_w[3] >= 39.0, "unrelated viewport bottom fade width {} < 39 pt", other_w[3]);
    assert!(other_off[3] <= 0.02, "unrelated viewport bottom fade offset {} > 0.02", other_off[3]);

    // Render ONE frame with rt.fade_stops() and verify BOTH curves evaluate simultaneously:
    // the airborne red flight follows STOP_SOURCE_STOPS, while the mounted green viewport
    // simultaneously follows STOP_OTHER_STOPS.
    let y_mid = (flight_layer.clip[1] + first_w[1] * 0.45).floor() as usize;
    let y_q3 = (flight_layer.clip[1] + first_w[1] * 0.80).floor() as usize;
    let y_other_mid = (other_green.clip[3] - other_w[3] * 0.45).floor() as usize;
    let frame = render_stop_frame(&rt, rt.fade_stops());
    let r_mid = pixel_chan(&frame, 200, y_mid, 2);
    let r_q3 = pixel_chan(&frame, 200, y_q3, 2);
    let g_other = pixel_chan(&frame, 20, y_other_mid, 1);
    assert!(r_mid <= 18, "frame 1 flight x~0.46 must follow source stop curve, got red={r_mid}");
    assert!(r_q3 >= 240, "frame 1 flight x~0.81 must jump near alpha 0.96 on source stop curve, got red={r_q3}");
    assert!(g_other >= 225, "frame 1 unrelated viewport x~0.45 must simultaneously follow its own stop curve, got green={g_other}");
    let wrong_other_frame = render_stop_frame(&rt, source_stops);
    let g_other_wrong = pixel_chan(&wrong_other_frame, 20, y_other_mid, 1);
    assert!(g_other_wrong <= 18, "sanity: source stop curve would dim unrelated viewport at x~0.45, got green={g_other_wrong}");

    // Mid-flight re-match while the unrelated stop viewport stays mounted preserves BOTH curves.
    rt.update(|s, _| s.rematch_open = true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty(), "re-matched flight must remain airborne");
    assert_eq!(rt.fade_stops(), other_stops);
    let flight_layer_2 = *rt.instances.iter()
        .find(|q| q.layer_fade_stops() == Some(source_stops))
        .expect("re-matched flight must keep isolated per-layer fade_stops scope");
    let (second_w, second_off) = unpack_fade(flight_layer_2.fade);
    assert!(second_w[1] >= 20.0, "re-matched top fade width {} < 20 pt", second_w[1]);
    assert!(second_off[1] <= 0.02, "re-matched top fade offset {} > 0.02", second_off[1]);
    let y_mid_2 = (flight_layer_2.clip[1] + second_w[1] * 0.45).floor() as usize;
    let y_q3_2 = (flight_layer_2.clip[1] + second_w[1] * 0.80).floor() as usize;
    let frame2 = render_stop_frame(&rt, rt.fade_stops());
    let r_mid_2 = pixel_chan(&frame2, 200, y_mid_2, 2);
    let r_q3_2 = pixel_chan(&frame2, 200, y_q3_2, 2);
    let g_other_2 = pixel_chan(&frame2, 20, y_other_mid, 1);
    assert!(r_mid_2 <= 18, "re-matched flight x~0.46 must still follow source stop curve, got red={r_mid_2}");
    assert!(r_q3_2 >= 240, "re-matched flight x~0.81 must still follow source stop curve, got red={r_q3_2}");
    assert!(g_other_2 >= 225, "re-matched unrelated viewport x~0.45 must still follow its own stop curve, got green={g_other_2}");

    // Landing removes the flight's isolated layer and leaves the unrelated viewport intact.
    land_stop_flight(&mut rt);
    assert_eq!(rt.fade_stops(), other_stops);
    assert!(rt.instances.iter().all(|q| q.layer_fade_stops().is_none()), "landing must drop flight fade_stops layer");
    let landed = stop_rect_by_color(&rt, STOP_PIC_COLOR);
    assert_eq!(landed.clip, NO_CLIP);
    assert_eq!(landed.fade, [0; 4]);
    let landed_frame = render_stop_frame(&rt, rt.fade_stops());
    let g_other_landed = pixel_chan(&landed_frame, 20, y_other_mid, 1);
    assert!(g_other_landed >= 225, "landed unrelated viewport must keep its own stop curve, got green={g_other_landed}");
}
