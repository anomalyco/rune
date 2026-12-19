use super::*;
use crate::render::Instance;
use crate::{Color, MotionElement, ScrollSpec};
use rune_motion::{AnimExt, Curve, Easing, Velocity};

const PIC_COLOR: Color = Color { r: 0.9, g: 0.2, b: 0.4, a: 1.0 };

struct GalleryApp {
    open: bool,
    active: usize,
    in_place: bool,
    linear_tween: bool,
}

impl Default for GalleryApp {
    fn default() -> Self {
        Self { open: true, active: 0, in_place: false, linear_tween: false }
    }
}

fn gallery_view(s: &GalleryApp, _: &mut Cx<GalleryApp>) -> El {
    let make_pic = |key: &'static str, w: f32, h: f32| {
        let mut e = el().key(key).matched("pic").size(w, h).fill(PIC_COLOR);
        if s.linear_tween {
            e = e.matched_motion(Curve::tween(0.24, Easing::LINEAR).velocity(Velocity::Zero));
        }
        if s.in_place {
            e = e.matched_in_place();
        }
        e
    };

    let cell0 = el().key("cell-0").size(80.0, 80.0);
    let cell0 = if !s.open && s.active == 0 { cell0.child(make_pic("pic-0", 80.0, 80.0)) } else { cell0 };
    let cell1 = el().key("cell-1").size(80.0, 80.0);
    let cell1 = if !s.open && s.active == 1 { cell1.child(make_pic("pic-1", 80.0, 80.0)) } else { cell1 };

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
        .scroll(ScrollSpec { stick_bottom: false })
        .child(content);

    let mut root = el().key("root").size(400.0, 300.0).child(grid);
    if s.open {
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

fn pic_instance(rt: &Runtime<GalleryApp>) -> Instance {
    *rt.instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(q, PIC_COLOR))
        .expect("picture quad emitted")
}

fn clipped_visible_pt(inst: &Instance, scale: f32) -> [f32; 4] {
    let r = inst.rect.map(|v| v / scale);
    let c = inst.clip.map(|v| v / scale);
    let x0 = r[0].max(c[0]);
    let y0 = r[1].max(c[1]);
    let x1 = (r[0] + r[2]).min(c[2]);
    let y1 = (r[1] + r[3]).min(c[3]);
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

fn visible_area_fraction(inst: &Instance, scale: f32) -> f32 {
    let r = inst.rect.map(|v| v / scale);
    let v = clipped_visible_pt(inst, scale);
    let total = (r[2] * r[3]).max(1e-6);
    (v[2] * v[3]) / total
}

fn assert_reports_match_painted(rt: &Runtime<GalleryApp>, key: &str, inst: &Instance, scale: f32, ctx: &str) {
    let want_vis = clipped_visible_pt(inst, scale);
    let el_info = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{ctx}: element {key:?} missing from elements()"));
    for k in 0..4 {
        assert!(
            (el_info.visible[k] - want_vis[k]).abs() < 1.0,
            "{ctx}: ElementInfo::visible {:?} != painted {:?} (clip={:?}, rect={:?})",
            el_info.visible,
            want_vis,
            inst.clip,
            inst.rect,
        );
    }
    let mut motion_els: Vec<MotionElement> = Vec::new();
    rt.motion_elements(&mut motion_els);
    let m_info = motion_els
        .iter()
        .find(|m| rt.element_path(m.id).and_then(|p| p.1) == Some(key))
        .unwrap_or_else(|| panic!("{ctx}: element {key:?} missing from motion_elements()"));
    for k in 0..4 {
        assert!(
            (m_info.visible[k] - el_info.visible[k]).abs() < 0.5,
            "{ctx}: MotionElement::visible {:?} != ElementInfo::visible {:?}",
            m_info.visible,
            el_info.visible,
        );
    }
}

fn scroll_grid_instant(rt: &mut Runtime<GalleryApp>, y: f32) {
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to("grid", 0.0, y);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(0.5);
}

#[test]
fn fullscreen_to_clipped_scrolled_grid_starts_unclipped_closes_monotonically_and_lands_exact() {
    let mut rt = Runtime::new(GalleryApp::default(), gallery_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    scroll_grid_instant(&mut rt, 120.0);

    rt.update(|s, _| s.open = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty(), "closing flight must be airborne");

    let first = pic_instance(&rt);
    let first_frac = visible_area_fraction(&first, 1.0);
    assert!(
        first_frac >= 0.97,
        "first closing frame must show >= 97% of picture area (got {first_frac:.3}, clip={:?}, rect={:?})",
        first.clip,
        first.rect,
    );
    assert!(
        first.clip[0] < 10.0 && first.clip[1] < 10.0,
        "first closing frame must not be cut by grid clip (60, 60): {:?}",
        first.clip,
    );
    assert_reports_match_painted(&rt, "pic-0", &first, 1.0, "frame 1");

    let mut prev_clip = first.clip;
    for f in 2..=180 {
        rt.frame(1.0 / 60.0);
        let inst = pic_instance(&rt);
        assert!(
            inst.clip[0] >= prev_clip[0] - 1e-3
                && inst.clip[1] >= prev_clip[1] - 1e-3
                && inst.clip[2] <= prev_clip[2] + 1e-3
                && inst.clip[3] <= prev_clip[3] + 1e-3,
            "frame {f}: clip edges must only close in: prev={prev_clip:?} -> cur={:?}",
            inst.clip,
        );
        assert_reports_match_painted(&rt, "pic-0", &inst, 1.0, &format!("frame {f}"));
        prev_clip = inst.clip;
        if rt.motion.flying.is_empty() {
            break;
        }
    }

    assert!(rt.motion.flying.is_empty(), "closing flight must settle");
    let landed = pic_instance(&rt);
    assert_eq!(landed.clip, [60.0, 60.0, 400.0, 300.0]);
    let cell_rect = rt.presented("pic-0").expect("landed pic-0").0;
    for k in 0..4 {
        let want = [60.0, 60.0, 80.0, 80.0][k];
        assert!((cell_rect[k] - want).abs() < 0.5, "landed rect {cell_rect:?} != [60, 60, 80, 80]");
    }
}

#[test]
fn partially_scrolled_destination_tile_lands_without_clip_step_and_handles_hidpi() {
    let scale = 2.0f32;
    let mut rt = Runtime::new(GalleryApp::default(), gallery_view, (400.0, 300.0), Env::new(true, scale));
    rt.frame(0.0);
    // Scroll 160 pt so cell-0 sits at y = 20..100 (top half clipped above grid top y = 60).
    scroll_grid_instant(&mut rt, 160.0);

    rt.update(|s, _| s.open = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty());

    let first = pic_instance(&rt);
    let first_frac = visible_area_fraction(&first, scale);
    assert!(
        first_frac >= 0.97,
        "first frame into partially scrolled tile must still show >= 97% (got {first_frac:.3}, clip={:?})",
        first.clip,
    );
    assert_reports_match_painted(&rt, "pic-0", &first, scale, "hidpi frame 1");

    let mut last_flying_clip = first.clip;
    for f in 2..=180 {
        rt.frame(1.0 / 60.0);
        let inst = pic_instance(&rt);
        assert_reports_match_painted(&rt, "pic-0", &inst, scale, &format!("hidpi frame {f}"));
        if rt.motion.flying.is_empty() {
            // Smooth arrival at grid clip [120, 120, 800, 600] px with no sudden snap on landing.
            assert!(
                (inst.clip[1] - last_flying_clip[1]).abs() < 4.0,
                "landing frame stepped clip[1] from {} to {}",
                last_flying_clip[1],
                inst.clip[1],
            );
            break;
        }
        last_flying_clip = inst.clip;
    }

    assert!(rt.motion.flying.is_empty(), "hidpi flight must settle");
    let landed = pic_instance(&rt);
    assert_eq!(landed.clip, [120.0, 120.0, 800.0, 600.0]);
    let el_info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pic-0")).unwrap();
    for (k, want) in [60.0, 60.0, 80.0, 40.0].into_iter().enumerate() {
        assert!(
            (el_info.visible[k] - want).abs() < 0.5,
            "partially scrolled landed visible {:?} != [60, 60, 80, 40]",
            el_info.visible,
        );
    }
}

#[test]
fn flight_between_two_cells_in_same_clipped_grid_keeps_grid_clip_every_frame() {
    let mut rt = Runtime::new(
        GalleryApp { open: false, active: 0, ..Default::default() },
        gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    scroll_grid_instant(&mut rt, 120.0);

    rt.update(|s, _| s.active = 1);
    rt.frame(1.0 / 60.0);
    assert!(!rt.motion.flying.is_empty(), "cell-to-cell flight must be airborne");

    for f in 1..=180 {
        let inst = pic_instance(&rt);
        assert_eq!(
            inst.clip,
            [60.0, 60.0, 400.0, 300.0],
            "frame {f}: flight within one clip must keep exact grid clip every frame",
        );
        if rt.motion.flying.is_empty() {
            break;
        }
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.motion.flying.is_empty());
}

#[test]
fn reverse_clipped_to_unclipped_and_mid_flight_reversal_blend_continuously() {
    let mut rt = Runtime::new(
        GalleryApp { open: false, active: 0, linear_tween: true, ..Default::default() },
        gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    scroll_grid_instant(&mut rt, 120.0);

    // Open from clipped grid [60, 60, 400, 300] to fullscreen (unclipped) on a 0.24 s linear tween.
    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    let f0 = pic_instance(&rt);
    assert!((f0.clip[0] - 60.0).abs() < 0.5 && (f0.clip[1] - 60.0).abs() < 0.5, "starts at grid clip: {:?}", f0.clip);

    rt.frame(0.12); // t = 0.5 -> clip left/top opened halfway from 60 to 30.
    let mid = pic_instance(&rt);
    assert!((mid.clip[0] - 30.0).abs() < 1.5 && (mid.clip[1] - 30.0).abs() < 1.5, "midpoint clip ~30: {:?}", mid.clip);

    // Mid-flight reversal back into grid: must continue from ~30 without jumping to 0 or 60.
    rt.update(|s, _| s.open = false);
    rt.frame(0.0);
    let rev0 = pic_instance(&rt);
    assert!(
        (rev0.clip[0] - mid.clip[0]).abs() < 1.5 && (rev0.clip[1] - mid.clip[1]).abs() < 1.5,
        "reversal frame 0 must continue from mid-flight clip {:?}, got {:?}",
        mid.clip,
        rev0.clip,
    );
    rt.frame(0.12); // Halfway from 30 back to 60 -> ~45.
    let rev_mid = pic_instance(&rt);
    assert!(
        (rev_mid.clip[0] - 45.0).abs() < 2.0 && (rev_mid.clip[1] - 45.0).abs() < 2.0,
        "reversal midpoint ~45: {:?}",
        rev_mid.clip,
    );
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.motion.flying.is_empty());
    assert_eq!(pic_instance(&rt).clip, [60.0, 60.0, 400.0, 300.0]);

    // Full reverse open to landing restores NO_CLIP.
    rt.update(|s, _| s.open = true);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.motion.flying.is_empty());
    assert_eq!(pic_instance(&rt).clip, NO_CLIP);
}

#[test]
fn unclipped_flights_and_matched_in_place_preserve_existing_clip_semantics() {
    // 1. Tx::unclipped_flights stays NO_CLIP throughout the airborne flight and clips on landing.
    let mut rt = Runtime::new(
        GalleryApp { open: true, linear_tween: true, ..Default::default() },
        gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    scroll_grid_instant(&mut rt, 120.0);

    rt.update(|s, tx| {
        s.open = false;
        tx.unclipped_flights();
    });
    rt.frame(0.0);
    rt.frame(0.12);
    assert!(!rt.motion.flying.is_empty());
    assert_eq!(pic_instance(&rt).clip, NO_CLIP, "Tx::unclipped_flights must stay unclipped mid-flight");
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.motion.flying.is_empty());
    assert_eq!(pic_instance(&rt).clip, [60.0, 60.0, 400.0, 300.0]);

    // 2. El::matched_in_place stays inside its destination's clip from frame 1.
    let mut rt_ip = Runtime::new(
        GalleryApp { open: true, in_place: true, linear_tween: true, ..Default::default() },
        gallery_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_ip.frame(0.0);
    scroll_grid_instant(&mut rt_ip, 120.0);
    rt_ip.update(|s, _| s.open = false);
    rt_ip.frame(0.0);
    rt_ip.frame(1.0 / 60.0);
    assert!(!rt_ip.motion.flying.is_empty());
    assert_eq!(
        pic_instance(&rt_ip).clip,
        [60.0, 60.0, 400.0, 300.0],
        "El::matched_in_place must stay in destination clip from frame 1",
    );

    assert_eq!(std::mem::size_of::<El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104);
    assert!(std::mem::size_of::<Tx>() <= 400);
}