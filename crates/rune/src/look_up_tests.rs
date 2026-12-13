use super::*;
use crate::{
    Cx, El, Env, PointerPress, PopupAnchor, PopupItem, Runtime, SelectionMenuContext, TextStyle,
    Tx, col, el, text,
};

#[test]
fn sanitize_term_trims_rejects_blank_and_caps_utf8_boundary() {
    assert_eq!(sanitize_term(""), None);
    assert_eq!(sanitize_term("   \t\n\r  "), None);
    assert_eq!(sanitize_term("  serendipity \n"), Some("serendipity".to_owned()));

    // Exact 1024-byte ASCII string is preserved verbatim.
    let exact = "a".repeat(MAX_LOOK_UP_BYTES);
    assert_eq!(sanitize_term(&exact).as_deref(), Some(exact.as_str()));

    // Multi-byte UTF-8 straddling byte 1024 caps cleanly on a char boundary (never panics).
    let prefix = "a".repeat(MAX_LOOK_UP_BYTES - 2);
    let multi = format!("{prefix}🦀tail");
    let capped = sanitize_term(&multi).expect("capped term");
    assert!(capped.len() <= MAX_LOOK_UP_BYTES);
    assert_eq!(capped, prefix);

    // Pure 4-byte emoji stream caps at 256 emojis (1024 bytes).
    let emojis = "🦀".repeat(300);
    let capped_emojis = sanitize_term(&emojis).expect("capped emojis");
    assert_eq!(capped_emojis.len(), MAX_LOOK_UP_BYTES);
    assert_eq!(capped_emojis.chars().count(), 256);
}

#[test]
fn look_up_anchor_from_impls_and_macos_placement() {
    assert_eq!(LookUpAnchor::from("word"), LookUpAnchor::Key("word".into()));
    assert_eq!(LookUpAnchor::from(String::from("k")), LookUpAnchor::Key("k".into()));
    let owned = String::from("ref-k");
    assert_eq!(LookUpAnchor::from(&owned), LookUpAnchor::Key("ref-k".into()));
    assert_eq!(LookUpAnchor::from((12.0, 34.0)), LookUpAnchor::Point(12.0, 34.0));
    assert_eq!(LookUpAnchor::from([5.0, 6.0]), LookUpAnchor::Point(5.0, 6.0));
    assert_eq!(
        LookUpAnchor::from(PointerPress { x: 7.0, y: 8.0 }),
        LookUpAnchor::Point(7.0, 8.0)
    );
    assert_eq!(
        LookUpAnchor::from([1.0, 2.0, 30.0, 18.0]),
        LookUpAnchor::Rect([1.0, 2.0, 30.0, 18.0])
    );
    assert_eq!(
        LookUpAnchor::from(PopupAnchor::Key("anchor".into())),
        LookUpAnchor::Key("anchor".into())
    );
    assert_eq!(
        LookUpAnchor::from(PopupAnchor::Point(9.0, 10.0)),
        LookUpAnchor::Point(9.0, 10.0)
    );
    let ctx = SelectionMenuContext::new(
        PointerPress { x: 10.0, y: 20.0 },
        "hello".into(),
        None,
        [10.0, 20.0, 50.0, 18.0],
        Some("t".into()),
        "root/t".into(),
        None,
    );
    assert_eq!(LookUpAnchor::from(&ctx), LookUpAnchor::Rect([10.0, 20.0, 50.0, 18.0]));

    // Single-line box (1.0 < h <= 72.0): baseline at y + h * 0.8, font_size = h * 0.78.
    let (pt, size) = macos_placement([10.0, 20.0, 60.0, 20.0]);
    assert!((pt[0] - 10.0).abs() < 1e-6);
    assert!((pt[1] - 36.0).abs() < 1e-6);
    assert!((size - 15.6).abs() < 1e-5);

    // Point (h == 0.0), tiny (h == 1.0), and tall container (h > 72.0) use font_size = 0.0.
    assert_eq!(macos_placement([15.0, 25.0, 0.0, 0.0]), ([15.0, 25.0], 0.0));
    assert_eq!(macos_placement([15.0, 25.0, 40.0, 1.0]), ([15.0, 25.0], 0.0));
    assert_eq!(macos_placement([15.0, 25.0, 200.0, 120.0]), ([15.0, 25.0], 0.0));
}

#[test]
fn tx_look_up_records_resolves_anchors_respects_offscreen_and_drains_on_non_apple() {
    #[derive(Default)]
    struct S {
        show_badge: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let _ = cx;
        let mut root = col().key("root").size(300.0, 200.0).padding(10.0).child(
            el().key("btn")
                .size(80.0, 24.0)
                .on_press(|s: &mut S, tx: &mut Tx| {
                    s.show_badge = true;
                    tx.look_up("  ephemeral  ", "badge");
                }),
        );
        if s.show_badge {
            root = root.child(el().key("badge").size(100.0, 22.0));
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Out-of-frame update resolves Key, Point, Rect, ignores blank, sanitizes non-finite.
    rt.update(|_, tx| {
        tx.look_up("   ", (1.0, 2.0));
        tx.look_up("  quixotic ", "btn");
        tx.look_up("missing", "no-such-key");
        tx.look_up("point", (12.0, 34.0));
        tx.look_up("bad", (f32::NAN, 10.0));
    });
    let reqs = rt.take_look_up_requests();
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[0].term(), "quixotic");
    assert_eq!(reqs[0].anchor(), &LookUpAnchor::Key("btn".into()));
    let btn_rect = reqs[0].rect().expect("btn rect resolved");
    assert_eq!(btn_rect, [10.0, 10.0, 80.0, 24.0]);
    assert_eq!(reqs[1].term(), "missing");
    assert_eq!(reqs[1].rect(), None);
    assert_eq!(reqs[2].term(), "point");
    assert_eq!(reqs[2].rect(), Some([12.0, 34.0, 0.0, 0.0]));
    assert_eq!(reqs[3].term(), "bad");
    assert_eq!(reqs[3].rect(), None);
    assert!(rt.take_look_up_requests().is_empty());

    // Pressing button mounts "badge" and calls tx.look_up("ephemeral", "badge") in the same frame;
    // end-of-frame resolution must find the newly laid out badge rect.
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(0.0);
    let reqs = rt.take_look_up_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].term(), "ephemeral");
    let badge_rect = reqs[0].rect().expect("newly mounted badge rect resolved");
    assert!(badge_rect[2] >= 99.0 && badge_rect[3] >= 21.0, "{badge_rect:?}");

    // Suppressed while offscreen dialogs are suppressed.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| tx.look_up("suppressed", (10.0, 10.0)));
        assert!(rt.take_look_up_requests().is_empty());
    }

    // On non-Apple live hosts (open_urls_natively = true), requests drain & discard immediately.
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        rt.core_mut().host.open_urls_natively = true;
        rt.update(|_, tx| tx.look_up("discarded", (10.0, 10.0)));
        assert!(rt.take_look_up_requests().is_empty());
    }
}

#[test]
fn selection_menu_pick_triggers_look_up_with_selection_context_rect() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("page")
            .size(320.0, 120.0)
            .padding(12.0)
            .selection_group(true)
            .selection_menu(
                |_: &(), ctx, menu| {
                    if ctx.text().is_empty() {
                        menu
                    } else {
                        menu.item(PopupItem::new("look-up", "Look Up").symbol("book"))
                    }
                },
                |_: &mut (), id, ctx, tx| {
                    if id == "look-up" {
                        tx.look_up(ctx.text(), ctx);
                    }
                },
            )
            .child(
                text("Serendipity shines")
                    .key("body")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Select "Serendipity" (bytes 0..11) and right-click inside it.
    rt.update(|_, tx| tx.select_text("body", 0..11));
    rt.frame(0.0);
    let body = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("body"))
        .expect("body");
    let (x, y) = (body.rect[0] + 20.0, body.rect[1] + 10.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);

    let menu = rt.popup_menu().expect("selection menu open");
    assert!(menu.find("copy").is_some_and(|i| i.is_enabled()));
    assert!(menu.find("look-up").is_some_and(|i| i.is_enabled()));

    rt.resolve_popup(Some("look-up")).expect("pick look-up");
    rt.frame(0.0);
    let reqs = rt.take_look_up_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].term(), "Serendipity");
    let r = reqs[0].rect().expect("selection anchor rect");
    assert!(r[2] > 5.0 && r[3] > 5.0, "expected visible selection rect, got {r:?}");
}