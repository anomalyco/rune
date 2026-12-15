use rune::{Align, Cx, El, Env, Runtime, Side, col, el, text};

use crate::{Dialog, HoverCard, Kit, Placement, Popover, PopupItem, PopupList, popover, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn target_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key).unwrap_or_else(|| panic!("missing element keyed {key:?}")).target
}

fn click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

#[test]
fn popover_anchored_rect_places_and_flips() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let layer = vec![popover::anchored_rect(
            &k,
            col().key("card").size(100.0, 60.0),
            [120.0, 220.0, 10.0, 20.0],
            Placement::BottomStart,
            4.0,
        )];
        root(col().size(400.0, 260.0), layer)
    }

    let mut rt = Runtime::new((), view, (400.0, 260.0), Env::new(true, 1.0));
    settle(&mut rt);
    // Bottom (244..304) overflows 252 -> flips Top to 220 - 60 - 4 = 156.
    assert_eq!(target_of(&rt, "card"), [120.0, 156.0, 100.0, 60.0]);
}

#[test]
fn popup_list_anchored_rect_works_inside_modal_dialog_and_clears_on_anchor() {
    struct S {
        dialog_open: bool,
        open: bool,
        use_rect: bool,
        closes: usize,
        chosen: Option<String>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("dlg", "Composer")
            .open(s.dialog_open)
            .width(340.0)
            .height(240.0)
            .click_outside(true)
            .on_close(|s: &mut S| s.dialog_open = false)
            .child(el().key("composer").size(220.0, 32.0))
            .build(&k, &mut layer);

        let mut list = PopupList::<S>::new("mentions", "composer")
            .open(s.open)
            .width(140.0)
            .items([PopupItem::new("alice", "Alice"), PopupItem::new("bob", "Bob")])
            .on_choose(|s: &mut S, id, _| {
                s.chosen = Some(id.to_owned());
                s.open = false;
            })
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            });
        if s.use_rect {
            list = list.anchored_rect([180.0, 140.0, 2.0, 16.0], Side::Bottom, Align::Start, 4.0);
        } else {
            // Setting anchor_rect then calling .anchor() must clear the explicit rect.
            list = list
                .anchor_rect([180.0, 140.0, 2.0, 16.0])
                .anchored("composer", Side::Bottom, Align::Start, 4.0);
        }
        list.build(&k, &mut layer);
        root(col().size(500.0, 400.0), layer)
    }

    let mut rt = Runtime::new(
        S { dialog_open: true, open: true, use_rect: true, closes: 0, chosen: None },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let popup = target_of(&rt, "mentions-content");
    assert!((popup[0] - 180.0).abs() <= 1.0 && (popup[1] - 160.0).abs() <= 1.0, "popup={popup:?}");

    let row = find_el(&rt, "mentions-option-alice").expect("option mounted");
    assert!(!row.inert, "PopupList anchored_rect must stay interactive inside modal Dialog");
    click(&mut rt, row.target[0] + row.target[2] * 0.5, row.target[1] + row.target[3] * 0.5);
    assert_eq!(rt.state.chosen.as_deref(), Some("alice"));
    assert!(rt.state.dialog_open);

    // Re-open inside modal Dialog and click outside the popup: blocking scrim must dismiss popup
    // without dismissing the enclosing Dialog.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    let scrim_el = find_el(&rt, "mentions-scrim").expect("blocking scrim mounted");
    assert!(!scrim_el.inert, "PopupList blocking scrim must join modal live surface");
    click(&mut rt, 100.0, 120.0);
    assert!(!rt.state.open, "outside press inside modal Dialog must dismiss rect-anchored PopupList");
    assert_eq!(rt.state.closes, 1);
    assert!(rt.state.dialog_open, "dismissing PopupList must leave enclosing Dialog open");

    // Calling .anchored(...) after .anchor_rect(...) switches back to element-keyed anchoring.
    rt.update(|s, _| {
        s.open = true;
        s.use_rect = false;
    });
    settle(&mut rt);
    let comp = target_of(&rt, "composer");
    let keyed_popup = target_of(&rt, "mentions-content");
    assert!((keyed_popup[0] - comp[0]).abs() <= 1.0, "keyed={keyed_popup:?} comp={comp:?}");
}

#[test]
fn hover_card_anchor_rect_and_build_overlay() {
    struct S {
        open: bool,
        use_key: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut card = HoverCard::new("preview")
            .open(s.open)
            .width(120.0)
            .placement(Placement::BottomStart)
            .gutter(6.0)
            .child(text("Details"));
        if s.use_key {
            card = card.anchor_rect([200.0, 100.0, 20.0, 16.0]).anchor_key("ext");
        } else {
            card = card.anchor_key("ext").anchor_rect([200.0, 100.0, 20.0, 16.0]);
        }
        card.build_overlay(&k, &mut layer);
        let body = col().size(400.0, 300.0).child(el().key("ext").absolute(40.0, 40.0).size(60.0, 20.0));
        root(body, layer)
    }

    let mut rt = Runtime::new(S { open: false, use_key: false }, view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(find_el(&rt, "preview-card").is_none(), "closed build_overlay mounts nothing");
    assert!(find_el(&rt, "preview-trigger").is_none(), "build_overlay mounts no trigger wrapper");

    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    let r = target_of(&rt, "preview-card");
    assert_eq!((r[0], r[1]), (200.0, 122.0));

    rt.update(|s, _| s.use_key = true);
    settle(&mut rt);
    let r_key = target_of(&rt, "preview-card");
    assert_eq!((r_key[0], r_key[1]), (40.0, 66.0));
}

#[test]
fn popover_anchor_rect_arrow_and_triggerless_outside_dismiss() {
    struct S {
        open: bool,
        closes: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Popover::new("caret-pop")
            .open(s.open)
            .anchor_rect([180.0, 80.0, 40.0, 20.0])
            .placement(Placement::Bottom)
            .gutter(4.0)
            .width(160.0)
            .arrow(true)
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
            .child(text("Quick action"))
            .build_overlay(&k, &mut layer);
        root(col().size(400.0, 300.0), layer)
    }

    let mut rt = Runtime::new(S { open: true, closes: 0 }, view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Popover centered horizontally on rect [180..220] -> center = 200, panel x = 120..280.
    let panel = target_of(&rt, "caret-pop-content");
    assert!((panel[0] - 120.0).abs() <= 1.0, "panel={panel:?}");
    // Arrow is centered on anchor center x = 200.
    let arrow = target_of(&rt, "arrow");
    let arrow_cx = arrow[0] + arrow[2] * 0.5;
    assert!((arrow_cx - 200.0).abs() <= 1.5, "arrow={arrow:?} panel={panel:?}");

    // Triggerless outside-click scrim must dismiss on click outside the popover.
    click(&mut rt, 20.0, 20.0);
    assert!(!rt.state.open, "outside press must dismiss triggerless anchor_rect popover");
    assert_eq!(rt.state.closes, 1);
}