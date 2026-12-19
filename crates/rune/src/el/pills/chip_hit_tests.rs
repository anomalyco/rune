use crate::el::{PillStyle, col, text};
use crate::{Cx, El, Env, Runtime, TextStyle};

fn image(w: u32, h: u32) -> crate::Pixels {
    let p = crate::Pixels::new();
    p.set(w, h, vec![255; (w * h * 4) as usize]);
    p
}

#[test]
fn pill_with_image_and_link_hit_tests_leading_image_and_recolors_chip_on_hover() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
    assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);

    const BORDER: crate::Color = crate::Color { r: 0.2, g: 0.5, b: 0.9, a: 1.0 };
    const BG: crate::Color = crate::Color { r: 0.2, g: 0.5, b: 0.9, a: 0.25 };
    const HOVER_BG: crate::Color = crate::Color { r: 0.9, g: 0.3, b: 0.2, a: 0.45 };
    const CAPSULE: PillStyle = PillStyle::new().bg(BG).ring(BORDER, 1.0).radius(999.0);

    #[derive(Default)]
    struct App {
        logo: crate::Pixels,
        clicked: Vec<String>,
        hovered: Vec<Option<String>>,
    }

    let mut rt = Runtime::new(
        App { logo: image(16, 16), ..Default::default() },
        |s: &App, _: &mut Cx<App>| {
            col().key("root").padding(8.0).child(
                text("open @Gmail now")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .pill_with_image(5..11, CAPSULE, s.logo.clone())
                    .link(crate::Link::new(5..11, "plugin:gmail").hover(crate::LinkPaint::new().bg(HOVER_BG)))
                    .on_link(|st: &mut App, url, _| st.clicked.push(url.to_owned()))
                    .on_link_hover(|st: &mut App, url, _, _| st.hovered.push(url.map(str::to_owned))),
            )
        },
        (320.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    let chip = rt
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.params[0] > 0.5 && q.border[3] > 0.5)
        .copied()
        .expect("ringed pill chip rect");
    let img = rt
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Image))
        .copied()
        .expect("leading pill image");
    let link_el = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "link" && e.key.as_deref() == Some("plugin:gmail"))
        .expect("link element");
    assert_eq!(link_el.label.as_deref(), Some("@Gmail"));
    assert!(
        link_el.rect[0] <= img.rect[0] + 0.5 && link_el.rect[0] + link_el.rect[2] >= chip.rect[0] + chip.rect[2] - 0.5,
        "link element rect {:?} must cover full pill chip {:?} including image {:?}",
        link_el.rect,
        chip.rect,
        img.rect,
    );

    // Hovering and clicking directly over the leading image inside the pill hits link_at
    // and recolors the full pill chip in place without emitting a duplicate inner rect.
    let (ix, iy) = (img.rect[0] + img.rect[2] * 0.5, img.rect[1] + img.rect[3] * 0.5);
    rt.pointer_move(ix, iy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovered.last().and_then(|u| u.as_deref()), Some("plugin:gmail"));
    let hover_rects: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && q.params[0] > 0.5)
        .copied()
        .collect();
    assert_eq!(hover_rects.len(), 1, "hover keeps single ringed pill chip: {hover_rects:?}");
    assert_eq!(hover_rects[0].rect, chip.rect, "hover recolors exact pill chip rect");
    assert!((hover_rects[0].radii[0] - chip.radii[0]).abs() < 0.01, "capsule radius preserved on hover");
    assert!((hover_rects[0].fill[3] - HOVER_BG.a).abs() < 0.02, "chip fill switched to hover bg: {:?}", hover_rects[0].fill);

    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.clicked, ["plugin:gmail"]);

    // Moving outside the pill (over "open") leaves hover.
    rt.pointer_move(10.0, iy);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.hovered.last(), Some(&None));
}

#[test]
fn trailing_on_last_line_replacement_recomputes_propagated_flags() {
    use crate::el::ElFlags;

    let reg = crate::RetainedRegion::new();
    let retained_badge = reg.view("badge", |_: &(), _| crate::text("b"));
    let el = crate::text("hello").trailing_on_last_line(4.0, retained_badge);
    assert!(el.flags.has(ElFlags::HAS_RETAINED));

    // Replacing the retained trailing child with a plain child must clear HAS_RETAINED.
    let el = el.trailing_on_last_line(4.0, crate::text("plain"));
    assert!(
        !el.flags.has(ElFlags::HAS_RETAINED),
        "replacing retained trailing child with plain child must clear HAS_RETAINED"
    );

    // If another retained child still exists, replacing the trailing child preserves HAS_RETAINED.
    let other_reg = crate::RetainedRegion::new();
    let el = crate::text("hello")
        .child(other_reg.view("other", |_: &(), _| crate::text("o")))
        .trailing_on_last_line(4.0, reg.view("badge2", |_: &(), _| crate::text("b2")))
        .trailing_on_last_line(4.0, crate::text("plain"));
    assert!(
        el.flags.has(ElFlags::HAS_RETAINED),
        "remaining retained child must keep HAS_RETAINED set after trailing replacement"
    );
}
