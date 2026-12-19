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
use crate::{
    Color, Cx, El, Env, InlineImage, NativeView, PillStyle, Pixels, Runtime, TextStyle, col, el,
    memo, rich, text,
};

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0]).spatial_nodes(rt.spatial_nodes());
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
            .filter(|i| i.kind() == Some(crate::render::Kind::Image))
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
    let rect_fills: Vec<[f32; 4]> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).map(|i| i.fill).collect();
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
fn smart_invert_inline_images_and_pill_images_propagate_invert_flag_and_opt_out() {
    let photo = Pixels::new();
    // Coral pixel (204, 51, 102, 255) -> inverted under Smart Invert to (51, 204, 153, 255).
    photo.set(8, 8, [204, 51, 102, 255].repeat(64));

    const BODY: &str = "a \u{FFFC} b";
    let start = BODY.find('\u{FFFC}').unwrap();
    let end = start + '\u{FFFC}'.len_utf8();

    struct InlineState {
        photo: Pixels,
        range: std::ops::Range<usize>,
    }

    fn view(s: &InlineState, _: &mut Cx<InlineState>) -> El {
        let font = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(200.0, 120.0)
            // 0: Inline image in rich text -> auto-exempt under Smart Invert (IMAGE_FLAG_INVERT = 64).
            .child(
                rich(BODY, vec![])
                    .key("inline-auto")
                    .font(font)
                    .inline_image(s.range.clone(), InlineImage::new(s.photo.clone(), 16.0, 16.0, 0.0)),
            )
            // 1: Inline image explicitly opted out -> clears IMAGE_FLAG_INVERT.
            .child(
                rich(BODY, vec![])
                    .key("inline-opt-out")
                    .font(font)
                    .inline_image(s.range.clone(), InlineImage::new(s.photo.clone(), 16.0, 16.0, 0.0))
                    .ignores_invert_colors(false),
            )
            // 2: Leading pill image -> auto-exempt under Smart Invert (IMAGE_FLAG_INVERT = 64).
            .child(
                text("open @App now")
                    .key("pill-auto")
                    .font(font)
                    .pill_with_image(5..9, PillStyle::default(), s.photo.clone()),
            )
            // 3: Leading pill image explicitly opted out -> clears IMAGE_FLAG_INVERT.
            .child(
                text("open @App now")
                    .key("pill-opt-out")
                    .font(font)
                    .pill_with_image(5..9, PillStyle::default(), s.photo.clone())
                    .ignores_invert_colors(false),
            )
    }

    let mut rt = Runtime::new(
        InlineState { photo, range: start..end },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);

    let img_quads = |rt: &Runtime<InlineState>| -> Vec<(u32, [f32; 4])> {
        rt.instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Image))
            .map(|i| ((i.params[2].max(0.0) + 0.5) as u32, i.rect))
            .collect()
    };

    // With Smart Invert OFF, zero inline/pill KIND_IMAGE quads carry IMAGE_FLAG_INVERT (bit 64).
    let quads_off = img_quads(&rt);
    assert_eq!(quads_off.len(), 4, "expected 2 inline images + 2 pill images: {quads_off:?}");
    assert!(quads_off.iter().all(|&(f, _)| (f & shader_consts::IMAGE_FLAG_INVERT) == 0));

    // With Smart Invert ON, default inline & pill images carry bit 64; opted-out ones clear it.
    rt.set_invert_colors(true);
    rt.frame(1.0 / 60.0);
    let quads_on = img_quads(&rt);
    assert_eq!(quads_on.len(), 4);
    assert_ne!(quads_on[0].0 & shader_consts::IMAGE_FLAG_INVERT, 0, "auto inline_image must set IMAGE_FLAG_INVERT");
    assert_eq!(quads_on[1].0 & shader_consts::IMAGE_FLAG_INVERT, 0, "opted-out inline_image must clear IMAGE_FLAG_INVERT");
    assert_ne!(quads_on[2].0 & shader_consts::IMAGE_FLAG_INVERT, 0, "auto pill_with_image must set IMAGE_FLAG_INVERT");
    assert_eq!(quads_on[3].0 & shader_consts::IMAGE_FLAG_INVERT, 0, "opted-out pill_with_image must clear IMAGE_FLAG_INVERT");

    // Verify cpu_boot samples pre-inverted coral for the exempt inline image and original coral for opted-out.
    let px_on = render_cpu(&rt, 200, 120);
    let sample_center = |r: [f32; 4]| {
        let cx = (r[0] + r[2] * 0.5).floor() as u32;
        let cy = (r[1] + r[3] * 0.5).floor() as u32;
        rgba_at(&px_on, 200, cx, cy)
    };
    let auto_px = sample_center(quads_on[0].1);
    let opt_out_px = sample_center(quads_on[1].1);
    assert!(
        (auto_px[0] as i32 - 51).abs() <= 1 && (auto_px[1] as i32 - 204).abs() <= 1 && (auto_px[2] as i32 - 153).abs() <= 1,
        "exempt inline_image must pre-invert in cpu_boot: {auto_px:?}",
    );
    assert_eq!(opt_out_px, [204, 51, 102, 255], "opted-out inline_image stays un-inverted");

    // Turning Smart Invert back OFF clears bit 64 on all inline/pill quads.
    rt.set_invert_colors(false);
    rt.frame(2.0 / 60.0);
    assert!(img_quads(&rt).iter().all(|&(f, _)| (f & shader_consts::IMAGE_FLAG_INVERT) == 0));
}

#[cfg(feature = "media")]
#[test]
fn smart_invert_video_and_native_surface_propagate_invert_flag_and_opt_out() {
    use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface, SURFACE_FLAG_INVERT, SurfaceFit};

    assert_eq!(
        SURFACE_FLAG_INVERT,
        shader_consts::IMAGE_FLAG_INVERT,
        "video shader invert bit must match IMAGE_FLAG_INVERT (bit 64)",
    );

    let surf = NativeSurface::new();
    surf.push_bytes(
        ByteFrame {
            width: 4,
            height: 4,
            format: Format::Bgra,
            color: ColorInfo::default(),
            planes: [[102, 51, 204, 255].repeat(16), Vec::new()],
        },
        1,
    )
    .unwrap();

    fn view(surf: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        col()
            .size(40.0, 60.0)
            // 0: Default native_surface/video -> automatically exempt under Smart Invert.
            .child(el().key("vid-auto").size(40.0, 20.0).native_surface(surf, SurfaceFit::Fit))
            // 1: Explicitly opted out -> does NOT pre-invert.
            .child(el().key("vid-opt-out").size(40.0, 20.0).native_surface(surf, SurfaceFit::Fit).ignores_invert_colors(false))
            // 2: Inside an explicit ignores_invert_colors(true) container -> pre-inverts once.
            .child(
                col()
                    .key("vid-exempt-box")
                    .size(40.0, 20.0)
                    .ignores_invert_colors(true)
                    .child(el().key("vid-in-box").size(40.0, 20.0).native_surface(surf, SurfaceFit::Fit)),
            )
    }

    let mut rt = Runtime::new(surf, view, (40.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 3);
    assert!(rt.surfaces.iter().all(|d| !d.invert_colors() && d.opacity > 0.0));
    let stamps_off: Vec<_> = rt.surfaces.iter().map(|d| d.stamp()).collect();

    // Smart Invert ON: default and exempt-container surfaces carry invert bit; opted-out clears it.
    rt.set_invert_colors(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.surfaces.len(), 3);
    assert!(rt.surfaces[0].invert_colors(), "auto native_surface must pre-invert under Smart Invert");
    assert!(!rt.surfaces[1].invert_colors(), "ignores_invert_colors(false) must opt native_surface out");
    assert!(rt.surfaces[2].invert_colors(), "native_surface inside ignores_invert_colors(true) must pre-invert");
    assert!((rt.surfaces[0].opacity.abs() - 1.0).abs() < 1e-6);
    assert_ne!(rt.surfaces[0].stamp(), stamps_off[0], "Smart Invert toggle must change SurfaceStamp");
    assert_eq!(rt.surfaces[1].stamp(), stamps_off[1], "opted-out surface stamp stays unchanged");

    // Smart Invert OFF restores non-inverted draws and stamps.
    rt.set_invert_colors(false);
    rt.frame(2.0 / 60.0);
    assert!(rt.surfaces.iter().all(|d| !d.invert_colors() && d.opacity > 0.0));
    assert_eq!(rt.surfaces[0].stamp(), stamps_off[0]);
}

#[test]
fn hot_el_and_node_sizes_unchanged_with_smart_invert_support() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    }
}