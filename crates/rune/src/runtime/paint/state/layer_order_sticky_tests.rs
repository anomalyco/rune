use crate::el::{Align, Side};
use crate::{Color, Cx, El, Env, Runtime, col, el};

fn quad_widths<S: 'static>(rt: &Runtime<S>) -> Vec<u32> {
    rt.core()
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect))
        .map(|i| i.rect[2].round() as u32)
        .collect()
}

#[test]
fn unrelated_sticky_header_does_not_reorder_anchored_overlay_above_later_sibling() {
    struct S {
        sticky: bool,
        pressed: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut hdr = el().key("hdr").size(40.0, 20.0).fill(Color::WHITE);
        if s.sticky {
            hdr = hdr.sticky_top(0.0);
        }
        let list = col()
            .key("list")
            .absolute(0.0, 0.0)
            .size(100.0, 100.0)
            .child(hdr)
            .child(el().key("row").size(41.0, 20.0).fill(Color::WHITE));
        let button = el()
            .key("button")
            .absolute(200.0, 20.0)
            .size(42.0, 20.0)
            .fill(Color::WHITE);
        let menu = el()
            .key("menu")
            .size(103.0, 100.0)
            .fill(Color::WHITE)
            .anchored("button", Side::Bottom, Align::Start, 8.0)
            .on_press(|s: &mut S| s.pressed.push("menu"));
        let note = el()
            .key("note")
            .absolute(200.0, 48.0)
            .size(104.0, 100.0)
            .fill(Color::WHITE)
            .on_press(|s: &mut S| s.pressed.push("note"));
        el().w_full().h_full().child(list).child(button).child(menu).child(note)
    }

    let mut rt = Runtime::new(S { sticky: false, pressed: Vec::new() }, view, (400.0, 400.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.frame(0.1);

    for (sticky, expected_widths, label) in [
        (false, vec![40, 41, 42, 103, 104], "initial-no-sticky"),
        (true, vec![41, 40, 42, 103, 104], "unrelated-sticky-on"),
        (false, vec![40, 41, 42, 103, 104], "unrelated-sticky-off"),
    ] {
        rt.update(|s, tx| {
            s.sticky = sticky;
            s.pressed.clear();
            tx.instant();
        });
        rt.frame(0.0);
        assert_eq!(rt.core().tree.has_sticky, sticky, "{label}: has_sticky");
        assert!(!rt.core().paint.has_lifted_anchors(), "{label}: menu should stay unlifted");
        assert_eq!(quad_widths(&rt), expected_widths, "{label}: paint order");
        assert_eq!(
            rt.element_at(250.0, 90.0).and_then(|p| p.key().map(str::to_owned)),
            Some("note".into()),
            "{label}: element_at",
        );
        let keys: Vec<String> = rt
            .elements_at(250.0, 90.0)
            .into_iter()
            .filter_map(|p| p.key().map(str::to_owned))
            .collect();
        assert_eq!(keys, vec!["note".to_owned(), "menu".to_owned()], "{label}: elements_at");

        rt.pointer_move(250.0, 90.0);
        rt.pointer_down(250.0, 90.0);
        rt.pointer_up(250.0, 90.0);
        rt.frame(0.0);
        assert_eq!(rt.state.pressed, vec!["note"], "{label}: press target");
    }
}

#[test]
fn sticky_sibling_lifts_overlays_only_in_same_parent_and_paint_order_band() {
    fn same_parent_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(300.0, 300.0)
            .child(el().key("sticky").size(40.0, 20.0).fill(Color::WHITE).sticky_top(0.0))
            .child(el().key("row").size(41.0, 20.0).fill(Color::WHITE))
            .child(
                el().key("menu")
                    .size(42.0, 20.0)
                    .fill(Color::WHITE)
                    .anchored("row", Side::Bottom, Align::Start, 0.0),
            )
            .child(
                el().key("modal")
                    .size(43.0, 20.0)
                    .fill(Color::WHITE)
                    .focusable(false)
                    .modal(false, |_: &mut ()| {}),
            )
            .child(el().key("plain").size(44.0, 20.0).fill(Color::WHITE))
            .child(
                el().key("menu-hi")
                    .size(50.0, 20.0)
                    .fill(Color::WHITE)
                    .paint_order(1)
                    .anchored("row", Side::Bottom, Align::Start, 0.0),
            )
            .child(
                el().key("note-hi")
                    .absolute(0.0, 0.0)
                    .size(51.0, 20.0)
                    .fill(Color::WHITE)
                    .paint_order(1),
            )
    }

    let mut rt = Runtime::new((), same_parent_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(quad_widths(&rt), vec![41, 44, 40, 42, 43, 50, 51]);

    fn unrelated_modal_and_raised_view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("list")
            .size(100.0, 100.0)
            .child(el().key("hdr").size(40.0, 20.0).fill(Color::WHITE).sticky_top(0.0))
            .child(el().key("row").size(41.0, 20.0).fill(Color::WHITE));
        let modal_host = col()
            .key("modal-host")
            .size(100.0, 100.0)
            .child(
                el().key("modal")
                    .size(45.0, 20.0)
                    .fill(Color::WHITE)
                    .focusable(false)
                    .modal(false, |_: &mut ()| {}),
            )
            .child(el().key("modal-note").absolute(0.0, 0.0).size(46.0, 20.0).fill(Color::WHITE));
        col()
            .size(300.0, 300.0)
            .child(list)
            .child(el().key("button").size(42.0, 20.0).fill(Color::WHITE))
            .child(
                el().key("raised-menu")
                    .size(43.0, 20.0)
                    .fill(Color::WHITE)
                    .anchored("button", Side::Bottom, Align::Start, 0.0)
                    .raise(),
            )
            .child(el().key("raised-note").absolute(0.0, 0.0).size(44.0, 20.0).fill(Color::WHITE).raise())
            .child(modal_host)
    }

    let mut rt2 = Runtime::new((), unrelated_modal_and_raised_view, (300.0, 300.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.frame(0.1);
    assert_eq!(quad_widths(&rt2), vec![41, 40, 42, 45, 46, 43, 44]);
}
