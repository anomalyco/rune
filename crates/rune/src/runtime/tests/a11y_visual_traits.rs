//! Headless tests for cross-platform accessibility visual traits (`Cx::bold_text`,
//! `Cx::button_shapes`, `Cx::differentiate_without_color`, `Cx::invert_colors`), reactive rebuilds
//! and memo invalidation, Smart Invert media & opt-in exemption parity (`El::ignores_invert_colors`,
//! `IMAGE_FLAG_INVERT`, `NativeViewDraw::ignores_invert_colors`, `cpu_boot`), and 64-bit struct
//! size invariants (`El == 160 B`, `Node == 144 B`).

use std::cell::Cell;
use std::rc::Rc;

use crate::color::srgb_decode;
use crate::runtime::Node;
use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::shader_consts;
use crate::render::{KIND_IMAGE, KIND_RECT};
use crate::{Color, Cx, El, Env, NativeView, Pixels, Runtime, col, el, memo, text};

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0]);
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn rgba_at(bgra: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]]
}

#[test]
fn a11y_visual_traits_default_false_and_trigger_reactive_view_and_memo_rebuilds() {
    #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
    struct Seen {
        bold: bool,
        shapes: bool,
        diff: bool,
        invert: bool,
    }

    struct Probe {
        seen: Rc<Cell<Seen>>,
        view_builds: Rc<Cell<usize>>,
        memo_builds: Rc<Cell<usize>>,
    }

    fn view(s: &Probe, cx: &mut Cx<Probe>) -> El {
        s.view_builds.set(s.view_builds.get() + 1);
        let cur = Seen {
            bold: cx.bold_text(),
            shapes: cx.button_shapes(),
            diff: cx.differentiate_without_color(),
            invert: cx.invert_colors(),
        };
        s.seen.set(cur);
        let memo_builds = s.memo_builds.clone();
        col().size(200.0, 120.0).child(memo("a11y-visual", 0u8, move || {
            memo_builds.set(memo_builds.get() + 1);
            text(format!("{:?}", cur))
        }))
    }

    let seen = Rc::new(Cell::new(Seen::default()));
    let view_builds = Rc::new(Cell::new(0));
    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        Probe {
            seen: seen.clone(),
            view_builds: view_builds.clone(),
            memo_builds: memo_builds.clone(),
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );

    assert!(!rt.bold_text());
    assert!(!rt.button_shapes());
    assert!(!rt.differentiate_without_color());
    assert!(!rt.invert_colors());

    rt.frame(0.0);
    assert_eq!(seen.get(), Seen::default());
    assert_eq!(view_builds.get(), 1);
    assert_eq!(memo_builds.get(), 1);

    // Redundant `false` writes must not dirty the runtime or rebuild memos.
    rt.set_bold_text(false);
    rt.set_button_shapes(false);
    rt.set_differentiate_without_color(false);
    rt.set_invert_colors(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(view_builds.get(), 1);
    assert_eq!(memo_builds.get(), 1);

    // Toggling each trait updates Runtime + Cx and rebuilds view and memo once.
    rt.set_bold_text(true);
    assert!(rt.bold_text());
    rt.frame(2.0 / 60.0);
    assert!(seen.get().bold);
    assert_eq!(view_builds.get(), 2);
    assert_eq!(memo_builds.get(), 2);

    rt.set_button_shapes(true);
    assert!(rt.button_shapes());
    rt.frame(3.0 / 60.0);
    assert!(seen.get().shapes);
    assert_eq!(view_builds.get(), 3);
    assert_eq!(memo_builds.get(), 3);

    rt.set_differentiate_without_color(true);
    assert!(rt.differentiate_without_color());
    rt.frame(4.0 / 60.0);
    assert!(seen.get().diff);
    assert_eq!(view_builds.get(), 4);
    assert_eq!(memo_builds.get(), 4);

    rt.set_invert_colors(true);
    assert!(rt.invert_colors());
    rt.frame(5.0 / 60.0);
    assert!(seen.get().invert);
    assert_eq!(view_builds.get(), 5);
    assert_eq!(memo_builds.get(), 5);

    // Redundant `true` writes remain no-ops.
    rt.set_bold_text(true);
    rt.set_button_shapes(true);
    rt.set_differentiate_without_color(true);
    rt.set_invert_colors(true);
    rt.frame(6.0 / 60.0);
    assert_eq!(view_builds.get(), 5);
    assert_eq!(memo_builds.get(), 5);

    // Turning all four back off restores false and triggers one combined rebuild.
    rt.set_bold_text(false);
    rt.set_button_shapes(false);
    rt.set_differentiate_without_color(false);
    rt.set_invert_colors(false);
    rt.frame(7.0 / 60.0);
    assert_eq!(seen.get(), Seen::default());
    assert_eq!(view_builds.get(), 6);
    assert_eq!(memo_builds.get(), 6);
}

#[test]
fn smart_invert_media_exemption_flags_cpu_pixels_and_native_view_parity() {
    let photo = Pixels::new();
    // Coral pixel (204, 51, 102, 255) -> inverted under Smart Invert to (51, 204, 153, 255).
    photo.set(8, 8, [204, 51, 102, 255].repeat(64));

    let mask = Pixels::new();
    mask.set(8, 8, [255, 255, 255, 255].repeat(64));

    let nv_default = NativeView::new();
    let nv_opted_out = NativeView::new();

    struct SceneState {
        photo: Pixels,
        mask: Pixels,
        nv_default: NativeView,
        nv_opted_out: NativeView,
    }

    fn view(s: &SceneState, _: &mut Cx<SceneState>) -> El {
        let coral = Color {
            r: srgb_decode(204.0 / 255.0),
            g: srgb_decode(51.0 / 255.0),
            b: srgb_decode(102.0 / 255.0),
            a: 1.0,
        };
        col()
            .size(40.0, 200.0)
            // 0: Untinted photo -> automatically exempt under Smart Invert.
            .child(el().key("photo-auto").size(40.0, 20.0).pixels(&s.photo))
            // 1: Untinted photo explicitly opted out -> does NOT invert.
            .child(el().key("photo-opt-out").size(40.0, 20.0).pixels(&s.photo).ignores_invert_colors(false))
            // 2: Tinted alpha mask -> UI chrome, does NOT set IMAGE_FLAG_INVERT.
            .child(el().key("mask-tinted").size(40.0, 20.0).pixels(&s.mask).pixels_tint(coral))
            // 3: Explicit opt-in container with nested opt-in (no double invert) and nested opt-out.
            .child(
                col()
                    .key("exempt-box")
                    .size(40.0, 60.0)
                    .ignores_invert_colors(true)
                    .child(el().key("exempt-fill").size(40.0, 20.0).fill(coral))
                    .child(el().key("exempt-nested").size(40.0, 20.0).fill(coral).ignores_invert_colors(true))
                    .child(el().key("exempt-cancel").size(40.0, 20.0).fill(coral).ignores_invert_colors(false)),
            )
            // 4 & 5: Native views (default exempt vs explicit opt-out).
            .child(el().key("nv-auto").size(40.0, 20.0).native_view(&s.nv_default))
            .child(el().key("nv-opt-out").size(40.0, 20.0).native_view(&s.nv_opted_out).ignores_invert_colors(false))
    }

    let mut rt = Runtime::new(
        SceneState { photo, mask, nv_default, nv_opted_out },
        view,
        (40.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);

    // Native view exemption metadata is always present for UIView.accessibilityIgnoresInvertColors.
    let nvs = rt.native_views();
    assert_eq!(nvs.len(), 2);
    assert!(nvs[0].ignores_invert_colors, "native_view defaults to ignores_invert_colors = true");
    assert!(!nvs[1].ignores_invert_colors, "ignores_invert_colors(false) must opt native_view out");

    // With Smart Invert OFF, zero KIND_IMAGE instances carry IMAGE_FLAG_INVERT.
    let img_flags = |rt: &Runtime<SceneState>| -> Vec<u32> {
        rt.instances
            .iter()
            .filter(|i| i.params[1] == KIND_IMAGE)
            .map(|i| (i.params[2].max(0.0) + 0.5) as u32)
            .collect()
    };
    let flags_off = img_flags(&rt);
    assert_eq!(flags_off.len(), 3);
    assert!(flags_off.iter().all(|&f| (f & shader_consts::IMAGE_FLAG_INVERT) == 0));

    let px_off = render_cpu(&rt, 40, 200);
    assert_eq!(rgba_at(&px_off, 40, 20, 10), [204, 51, 102, 255]);
    assert_eq!(rgba_at(&px_off, 40, 20, 30), [204, 51, 102, 255]);

    // Turn Smart Invert ON: untinted auto photo gets IMAGE_FLAG_INVERT; opted-out photo and tinted mask do not.
    rt.set_invert_colors(true);
    rt.frame(1.0 / 60.0);
    let flags_on = img_flags(&rt);
    assert_eq!(flags_on.len(), 3);
    assert_ne!(flags_on[0] & shader_consts::IMAGE_FLAG_INVERT, 0, "auto photo must set IMAGE_FLAG_INVERT");
    assert_eq!(flags_on[1] & shader_consts::IMAGE_FLAG_INVERT, 0, "opted-out photo must clear IMAGE_FLAG_INVERT");
    assert_eq!(flags_on[2] & shader_consts::IMAGE_FLAG_INVERT, 0, "tinted mask must not set IMAGE_FLAG_INVERT");

    // Verify cpu_boot pixel output under Smart Invert ON.
    let px_on = render_cpu(&rt, 40, 200);
    let auto_px = rgba_at(&px_on, 40, 20, 10);
    assert!((auto_px[0] as i32 - 51).abs() <= 1 && (auto_px[1] as i32 - 204).abs() <= 1 && (auto_px[2] as i32 - 153).abs() <= 1 && auto_px[3] == 255, "auto photo pre-inverted: {auto_px:?}");
    assert_eq!(rgba_at(&px_on, 40, 20, 30), [204, 51, 102, 255], "opted-out photo stays un-inverted");

    // Explicit opt-in fills: exempt-fill and nested exempt-nested both pre-invert ONCE; exempt-cancel stays un-inverted.
    let rect_fills: Vec<[f32; 4]> = rt.instances.iter().filter(|i| i.params[1] == KIND_RECT).map(|i| i.fill).collect();
    assert_eq!(rect_fills.len(), 3);
    let fill_px = rgba_at(&px_on, 40, 20, 70);
    let nested_px = rgba_at(&px_on, 40, 20, 90);
    let cancel_px = rgba_at(&px_on, 40, 20, 110);
    assert!((fill_px[0] as i32 - 51).abs() <= 1 && (fill_px[1] as i32 - 204).abs() <= 1 && (fill_px[2] as i32 - 153).abs() <= 1, "exempt fill: {fill_px:?}");
    assert_eq!(nested_px, fill_px, "nested ignores_invert_colors(true) must not double-invert");
    assert!((cancel_px[0] as i32 - 204).abs() <= 1 && (cancel_px[1] as i32 - 51).abs() <= 1 && (cancel_px[2] as i32 - 102).abs() <= 1, "nested ignores_invert_colors(false) restores normal fill: {cancel_px:?}");

    // Turning Smart Invert back OFF restores normal flags and pixels (PaintKeep invalidates cleanly).
    rt.set_invert_colors(false);
    rt.frame(2.0 / 60.0);
    assert!(img_flags(&rt).iter().all(|&f| (f & shader_consts::IMAGE_FLAG_INVERT) == 0));
    let px_restored = render_cpu(&rt, 40, 200);
    assert_eq!(rgba_at(&px_restored, 40, 20, 10), [204, 51, 102, 255]);
}

#[test]
fn hot_el_and_node_sizes_unchanged_with_smart_invert_support() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain 144 bytes");
    }
}