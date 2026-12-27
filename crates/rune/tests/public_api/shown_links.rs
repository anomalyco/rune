//! Tests for `Runtime::links`, `Tx::find_links`, and `Tx::find_links_erased`.

use rune::{
    Cx, El, Env, Key, KeyEvent, Link, Mods, Runtime, ShownLink, TextStyle, Tx, col, el, rich,
};

const WRAPPED: &str = "see the-first-part of-a-link";

#[derive(Clone, Copy, Default)]
enum Cover {
    #[default]
    None,
    Passive,
    FirstLine,
    LeftHalf,
    Full,
}

#[derive(Default)]
struct WrapState {
    cover: Cover,
    modal: bool,
    inert: bool,
    disabled: bool,
    hidden: bool,
    secure: bool,
}

fn wrap_view(s: &WrapState, _: &mut Cx<WrapState>) -> El {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut text = rich(WRAPPED, Vec::new())
        .key("body")
        .font(style)
        .w(130.0)
        .link(Link::new(4..WRAPPED.len(), "agent:one"))
        .on_link(|_: &mut WrapState, _, _: &mut Tx| {});
    if s.inert {
        text = text.inert();
    }
    if s.disabled {
        text = text.disabled(true);
    }
    if s.hidden {
        text = text.opacity(0.0);
    }
    if s.secure {
        text = text.secure();
    }
    let mut root = col().size(300.0, 300.0).child(text);
    match s.cover {
        Cover::None => {}
        Cover::Passive => {
            root = root.child(el().key("glass").absolute(0.0, 0.0).size(300.0, 300.0));
        }
        Cover::FirstLine => {
            root = root.child(
                el().key("lid-top")
                    .absolute(0.0, 0.0)
                    .size(300.0, 20.0)
                    .on_press(|_: &mut WrapState| {}),
            );
        }
        Cover::LeftHalf => {
            root = root.child(
                el().key("lid-left")
                    .absolute(0.0, 0.0)
                    .size(70.0, 20.0)
                    .on_press(|_: &mut WrapState| {}),
            );
        }
        Cover::Full => {
            root = root.child(
                el().key("lid")
                    .absolute(0.0, 0.0)
                    .size(300.0, 300.0)
                    .on_press(|_: &mut WrapState| {}),
            );
        }
    }
    if s.modal {
        let dialog = col()
            .key("dialog")
            .absolute(20.0, 120.0)
            .size(200.0, 100.0)
            .modal(true, |s: &mut WrapState| s.modal = false)
            .child(
                rich("open inside", Vec::new())
                    .font(style)
                    .link(Link::new(5..11, "agent:modal"))
                    .on_link(|_: &mut WrapState, _, _: &mut Tx| {}),
            );
        root = root.child(dialog);
    }
    root
}

#[test]
fn wrapped_link_reports_one_box_per_line_and_drops_covered_lines() {
    let mut rt = Runtime::new(WrapState::default(), wrap_view, (300.0, 300.0), Env::new(true, 1.0));
    assert!(rt.links("").is_empty(), "nothing reported before the first frame");

    rt.frame(0.0);
    let open = rt.links("");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, "agent:one");
    assert_eq!(open[0].lines.len(), 2, "expected wrapped link to span two lines: {open:?}");
    let [first, second] = [open[0].lines[0], open[0].lines[1]];
    assert!(first[0] > 0.0, "first line must start after leading plain text: {first:?}");
    assert!(second[1] >= first[1] + first[3] - 0.5, "second line must sit below first: {open:?}");
    assert!(!open[0].hovered && !open[0].focused);

    // A non-interactive overlay does not swallow presses, so both lines stay reachable.
    rt.update(|s, _| s.cover = Cover::Passive);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.links(""), open);

    // Covering only the first line drops it and keeps the second line.
    rt.update(|s, _| s.cover = Cover::FirstLine);
    rt.frame(1.0 / 60.0);
    let second_only = rt.links("");
    assert_eq!(second_only.len(), 1);
    assert_eq!(second_only[0].lines, vec![second]);

    // Partially covering the first line leaves its exposed right edge pressable.
    rt.update(|s, _| s.cover = Cover::LeftHalf);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.links("")[0].lines.len(), 2);

    // Covering the whole link omits it completely.
    rt.update(|s, _| s.cover = Cover::Full);
    rt.frame(1.0 / 60.0);
    assert!(rt.links("").is_empty());
}

#[test]
fn modal_inert_disabled_hidden_and_secure_links_are_omitted() {
    let mut rt = Runtime::new(WrapState::default(), wrap_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.links("agent:").len(), 1);

    rt.update(|s, _| s.modal = true);
    rt.frame(1.0 / 60.0);
    let ids: Vec<_> = rt.links("agent:").into_iter().map(|l| l.id).collect();
    assert_eq!(ids, vec!["agent:modal"]);

    let cases: [fn(&mut WrapState); 4] = [
        |s| *s = WrapState { inert: true, ..Default::default() },
        |s| *s = WrapState { disabled: true, ..Default::default() },
        |s| *s = WrapState { hidden: true, ..Default::default() },
        |s| *s = WrapState { secure: true, ..Default::default() },
    ];
    for set in cases {
        rt.update(|s, tx| { set(s); tx.instant(); });
        rt.frame(1.0 / 60.0);
        assert!(rt.links("").is_empty());
    }
}

#[test]
fn clips_trim_line_boxes_and_omit_clipped_out_lines() {
    fn view(clip_h: &f32, _: &mut Cx<f32>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(300.0, 300.0).child(
            col().size(90.0, *clip_h).clip_x().child(
                col().size(90.0, *clip_h).clip_y().child(
                    rich(WRAPPED, Vec::new())
                        .font(style)
                        .w(130.0)
                        .link(Link::new(4..WRAPPED.len(), "doc:wrap"))
                        .on_link(|_: &mut f32, _, _: &mut Tx| {}),
                ),
            ),
        )
    }

    let mut rt = Runtime::new(12.0f32, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let links = rt.links("");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].lines.len(), 1, "second line is clipped out: {links:?}");
    let line = links[0].lines[0];
    assert!(line[0] + line[2] <= 90.0 + 1e-3, "clipped horizontally to 90: {line:?}");
    assert!(line[1] + line[3] <= 12.0 + 1e-3, "clipped vertically to 12: {line:?}");

    rt.update(|h, tx| { *h = 0.0; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert!(rt.links("").is_empty());
}

#[test]
fn order_prefix_hover_focus_and_tx_find_links() {
    #[derive(Default)]
    struct State {
        typed: Vec<ShownLink>,
        erased: Vec<ShownLink>,
        nested: Option<usize>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let first = "alpha and beta";
        let second = "gamma";
        col()
            .size(300.0, 200.0)
            .child(
                rich(first, Vec::new())
                    .font(style)
                    .link(Link::new(0..5, "hint:a"))
                    .link(Link::new(10..14, "other:b"))
                    .on_link(|_: &mut State, _, _: &mut Tx| {}),
            )
            .child(
                rich(second, Vec::new())
                    .font(style)
                    .link(Link::new(0..5, "hint:c"))
                    .on_link(|_: &mut State, _, _: &mut Tx| {}),
            )
            .child(
                el().key("scan").size(80.0, 24.0).on_press(|_: &mut State, tx: &mut Tx| {
                    tx.find_links("hint:", |s: &mut State, links, tx| {
                        s.typed = links;
                        tx.find_links("", |s: &mut State, all, _| {
                            s.nested = Some(all.len());
                        });
                    });
                    tx.find_links_erased("other:", |st, links, _| {
                        if let Some(s) = st.cast::<State>() {
                            s.erased = links;
                        }
                    });
                }),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let all: Vec<_> = rt.links("").into_iter().map(|l| l.id).collect();
    assert_eq!(all, vec!["hint:a", "other:b", "hint:c"]);
    let hints: Vec<_> = rt.links("hint:").into_iter().map(|l| l.id).collect();
    assert_eq!(hints, vec!["hint:a", "hint:c"]);
    assert!(rt.links("missing:").is_empty());

    // Hover and keyboard focus are reflected on the matching ShownLink.
    let a_box = rt.links("hint:a")[0].lines[0];
    rt.pointer_move(a_box[0] + a_box[2] * 0.5, a_box[1] + a_box[3] * 0.5);
    rt.frame(1.0 / 60.0);
    let after_hover = rt.links("");
    assert!(after_hover[0].hovered && !after_hover[1].hovered && !after_hover[2].hovered);

    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let after_tab = rt.links("");
    assert!(after_tab[0].focused && !after_tab[1].focused && !after_tab[2].focused);

    // Deferred Tx::find_links and Tx::find_links_erased run after the handler, and nested
    // queries wait until the next frame.
    let (sx, sy) = rt.find("scan").unwrap();
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(1.0 / 60.0);
    let typed_ids: Vec<_> = rt.state.typed.iter().map(|l| l.id.as_str()).collect();
    let erased_ids: Vec<_> = rt.state.erased.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(typed_ids, vec!["hint:a", "hint:c"]);
    assert_eq!(erased_ids, vec!["other:b"]);
    assert_eq!(rt.state.nested, None, "nested find_links must defer to the next frame");

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nested, Some(3));
}
