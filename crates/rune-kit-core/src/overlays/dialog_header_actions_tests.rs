use rune::{Cursor, Cx, Direction, El, Env, Runtime, col, el};

use super::*;
use crate::{Badge, DialogMetrics};

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element key {key:?}"))
}

fn has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key))
}

fn assert_near(actual: f32, expected: f32, msg: &str) {
    assert!(
        (actual - expected).abs() < 0.5,
        "{msg}: expected {expected}, got {actual}"
    );
}

#[test]
fn unset_header_actions_preserves_exact_default_layout_and_no_extra_wrapper() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("plain", "Settings")
            .description("Manage workspace options.")
            .open(true)
            .width(400.0)
            .fit()
            .on_close(|_: &mut ()| {})
            .child(el().w_full().h(40.0))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let panel = elem(&rt, "plain-dialog");
    let header = elem(&rt, "header");
    let close = elem(&rt, "close");

    assert_eq!(
        close.path,
        format!("{}/close", header.path),
        "close button stays a direct child of header with zero wrapper overhead when unset"
    );
    assert_near(close.rect[0] + close.rect[2], panel.rect[0] + panel.rect[2] - 14.0, "default -2 mr");
    assert_near(close.rect[1], header.rect[1] + 14.0, "default -2 mt");
    assert_near(close.rect[2], 20.0, "default 20pt close width");
    assert_near(close.rect[3], 20.0, "default 20pt close height");
}

#[test]
fn header_actions_render_beside_close_with_and_without_close_and_description() {
    struct App {
        title: &'static str,
        description: Option<&'static str>,
        close_button: bool,
        with_on_close: bool,
        header: bool,
        use_batch: bool,
        rtl: bool,
        custom_close_size: Option<ControlSize>,
        help_clicks: usize,
        search_clicks: usize,
        closes: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        if let Some(size) = s.custom_close_size {
            k.metrics.dialog = Some(DialogMetrics {
                close_button_size: Some(size),
                ..DialogMetrics::kit(&k)
            });
        }
        let mut layer = Vec::new();
        let help = IconButton::new(k.glyph.search)
            .variant(IconButtonVariant::Ghost)
            .label("Search")
            .on_press(|s: &mut App| s.search_clicks += 1)
            .build(&k)
            .key("search-action");
        let badge = Badge::new("Beta").build(&k).key("status-badge");
        let copy = IconButton::new(k.glyph.copy)
            .variant(IconButtonVariant::Ghost)
            .label("Help")
            .on_press(|s: &mut App| s.help_clicks += 1)
            .build(&k)
            .key("help-action");

        let mut dlg = Dialog::new("hdr", s.title)
            .open(true)
            .width(340.0)
            .fit()
            .header(s.header)
            .close_button(s.close_button)
            .child(el().w_full().h(40.0));
        if let Some(desc) = s.description {
            dlg = dlg.description(desc);
        }
        if s.with_on_close {
            dlg = dlg.on_close(|s: &mut App| s.closes += 1);
        }
        if s.use_batch {
            dlg = dlg.header_actions([badge, help, copy]);
        } else {
            dlg = dlg.header_action(badge).header_action(help);
        }
        dlg.build(&k, &mut layer);
        let root = crate::root(col().w_full().h_full(), layer);
        if s.rtl { root.dir(Direction::Rtl) } else { root }
    }

    let mount = |state: App| {
        let mut rt = Runtime::new(state, view, (600.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt
    };

    // 1. With close button + description: actions sit before close, vertically centred with close,
    //    close keeps its -2 right offset, and clicking actions vs close fires the right handlers.
    let mut rt = mount(App {
        title: "Preferences",
        description: Some("Configure workspace defaults and keybindings."),
        close_button: true,
        with_on_close: true,
        header: true,
        use_batch: false,
        rtl: false,
        custom_close_size: None,
        help_clicks: 0,
        search_clicks: 0,
        closes: 0,
    });
    let panel = elem(&rt, "hdr-dialog");
    let header = elem(&rt, "header");
    let badge = elem(&rt, "status-badge");
    let search = elem(&rt, "search-action");
    let close = elem(&rt, "close");

    assert!(badge.rect[0] + badge.rect[2] < search.rect[0], "first action sits before second");
    assert_near(search.rect[0] - (badge.rect[0] + badge.rect[2]), 4.0, "4pt gap between actions");
    assert_near(close.rect[0] - (search.rect[0] + search.rect[2]), 4.0, "4pt gap before close");
    assert_near(
        close.rect[0] + close.rect[2],
        panel.rect[0] + panel.rect[2] - 14.0,
        "close keeps -2pt optical right edge",
    );
    let badge_mid_y = badge.rect[1] + badge.rect[3] * 0.5;
    let search_mid_y = search.rect[1] + search.rect[3] * 0.5;
    let close_mid_y = close.rect[1] + close.rect[3] * 0.5;
    assert_near(badge_mid_y, close_mid_y, "badge vertically centred with close");
    assert_near(search_mid_y, close_mid_y, "search button vertically centred with close");
    assert!(
        close.rect[1] + close.rect[3] < header.rect[1] + header.rect[3] - 16.0,
        "actions stay pinned near top of header when description is present"
    );

    let (sx, sy) = rt.find("search-action").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.016);
    assert_eq!(rt.state.search_clicks, 1);
    assert_eq!(rt.state.closes, 0);

    let (cx, cy) = rt.find("close").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.032);
    assert_eq!(rt.state.closes, 1);

    // 2. Without description + batch header_actions([..]): all three actions render in order before close.
    let mut rt_batch = mount(App {
        title: "A very long dialog title that must wrap onto multiple lines cleanly without overlapping header actions",
        description: None,
        close_button: true,
        with_on_close: true,
        header: true,
        use_batch: true,
        rtl: false,
        custom_close_size: None,
        help_clicks: 0,
        search_clicks: 0,
        closes: 0,
    });
    let b = elem(&rt_batch, "status-badge");
    let s = elem(&rt_batch, "search-action");
    let h = elem(&rt_batch, "help-action");
    let c = elem(&rt_batch, "close");
    assert_near(s.rect[0] - (b.rect[0] + b.rect[2]), 4.0, "batch gap 1");
    assert_near(h.rect[0] - (s.rect[0] + s.rect[2]), 4.0, "batch gap 2");
    assert_near(c.rect[0] - (h.rect[0] + h.rect[2]), 4.0, "batch gap before close");
    assert_near(s.rect[2], 24.0, "action button does not shrink under long title");
    assert_near(h.rect[2], 24.0, "second action button does not shrink under long title");
    assert_near(c.rect[2], 20.0, "close button does not shrink under long title");
    // Title text stays strictly left of the first header action with the 8pt header gap.
    let hdr = elem(&rt_batch, "header");
    let title_text = rt_batch
        .elements()
        .into_iter()
        .find(|e| e.path.starts_with(&format!("{}/", hdr.path)) && e.text.as_deref().is_some_and(|t| t.starts_with("A very long")))
        .expect("title text element");
    assert!(
        title_text.rect[0] + title_text.rect[2] <= b.rect[0] - 8.0 + 0.5,
        "long title wraps cleanly before header actions: title={:?} badge={:?}",
        title_text.rect,
        b.rect,
    );
    assert!(title_text.rect[3] > 20.0, "long title wraps onto multiple lines");
    let (hx, hy) = rt_batch.find("help-action").unwrap();
    rt_batch.pointer_down(hx, hy);
    rt_batch.pointer_up(hx, hy);
    rt_batch.frame(0.016);
    assert_eq!(rt_batch.state.help_clicks, 1);

    // 3. Without close button (close_button(false) and without on_close): actions still render at trailing edge.
    for (close_button, with_on_close) in [(false, true), (true, false)] {
        let rt_no_close = mount(App {
            title: "Inspector",
            description: Some("Details"),
            close_button,
            with_on_close,
            header: true,
            use_batch: false,
            rtl: false,
            custom_close_size: None,
            help_clicks: 0,
            search_clicks: 0,
            closes: 0,
        });
        assert!(!has_key(&rt_no_close, "close"), "no close button");
        let p = elem(&rt_no_close, "hdr-dialog");
        let b = elem(&rt_no_close, "status-badge");
        let s = elem(&rt_no_close, "search-action");
        assert_near(s.rect[0] - (b.rect[0] + b.rect[2]), 4.0, "gap between actions without close");
        assert_near(
            s.rect[0] + s.rect[2],
            p.rect[0] + p.rect[2] - 16.0,
            "trailing action aligns flush with header padding when close is absent",
        );
        assert_near(
            b.rect[1] + b.rect[3] * 0.5,
            s.rect[1] + s.rect[3] * 0.5,
            "actions stay vertically centred with each other without close",
        );
    }

    // 4. Custom DialogMetrics::close_button_size aligns actions and close inside header padding without -2 offset.
    let rt_metrics = mount(App {
        title: "Metrics",
        description: None,
        close_button: true,
        with_on_close: true,
        header: true,
        use_batch: false,
        rtl: false,
        custom_close_size: Some(ControlSize::Regular),
        help_clicks: 0,
        search_clicks: 0,
        closes: 0,
    });
    let pm = elem(&rt_metrics, "hdr-dialog");
    let sm = elem(&rt_metrics, "search-action");
    let cm = elem(&rt_metrics, "close");
    assert_near(cm.rect[2], 24.0, "regular metrics close width");
    assert_near(cm.rect[0] + cm.rect[2], pm.rect[0] + pm.rect[2] - 16.0, "metrics close flush with padding");
    assert_near(sm.rect[1] + sm.rect[3] * 0.5, cm.rect[1] + cm.rect[3] * 0.5, "aligned with metrics close");

    // 5. RTL mirrors order: close on far left, then second action, then first action, then title on right.
    let rt_rtl = mount(App {
        title: "تفضيلات",
        description: None,
        close_button: true,
        with_on_close: true,
        header: true,
        use_batch: false,
        rtl: true,
        custom_close_size: None,
        help_clicks: 0,
        search_clicks: 0,
        closes: 0,
    });
    let rb = elem(&rt_rtl, "status-badge");
    let rs = elem(&rt_rtl, "search-action");
    let rc = elem(&rt_rtl, "close");
    assert!(rc.rect[0] + rc.rect[2] < rs.rect[0], "RTL: close sits left of search");
    assert!(rs.rect[0] + rs.rect[2] < rb.rect[0], "RTL: search sits left of badge");

    // 6. header(false) omits both header and header actions.
    let rt_hidden = mount(App {
        title: "Hidden header",
        description: None,
        close_button: true,
        with_on_close: true,
        header: false,
        use_batch: false,
        rtl: false,
        custom_close_size: None,
        help_clicks: 0,
        search_clicks: 0,
        closes: 0,
    });
    assert!(!has_key(&rt_hidden, "header"));
    assert!(!has_key(&rt_hidden, "search-action"));
    assert!(!has_key(&rt_hidden, "status-badge"));
    assert!(!has_key(&rt_hidden, "close"));
}

#[test]
fn movable_dialog_header_actions_block_drag_and_keep_button_cursors() {
    #[derive(Default)]
    struct MoveApp {
        at: [f32; 2],
        moves: Vec<[f32; 2]>,
        action_clicks: usize,
        action_disabled: bool,
        press_cursor: Option<Cursor>,
        disabled_cursor: Option<Cursor>,
    }

    fn view(s: &MoveApp, cx: &mut Cx<MoveApp>) -> El {
        if let Some(c) = s.press_cursor {
            cx.press_cursor(c);
        }
        if let Some(c) = s.disabled_cursor {
            cx.disabled_cursor(c);
        }
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let help = IconButton::new(k.glyph.search)
            .variant(IconButtonVariant::Ghost)
            .label("Help")
            .disabled(s.action_disabled)
            .on_press(|s: &mut MoveApp| s.action_clicks += 1)
            .build(&k)
            .key("help-btn");
        Dialog::new("mov", "Inspector")
            .description("Drag title to move.")
            .open(true)
            .modal(false)
            .width(260.0)
            .fit()
            .header_action(help)
            .movable(s.at, |s: &mut MoveApp, at| {
                s.at = at;
                s.moves.push(at);
            })
            .on_close(|_: &mut MoveApp| {})
            .child(col().w(220.0).h(60.0))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        MoveApp {
            press_cursor: Some(Cursor::Pointer),
            disabled_cursor: Some(Cursor::NotAllowed),
            ..Default::default()
        },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let header = elem(&rt, "header");
    let (ax, ay) = rt.find("help-btn").expect("header action button");

    // Hovering enabled header action shows press cursor, not Grab.
    rt.pointer_move(header.rect[0] + 24.0, header.rect[1] + 20.0);
    assert_eq!(rt.cursor(), Cursor::Grab, "title area keeps Grab cursor");
    rt.pointer_move(ax, ay);
    assert_eq!(rt.cursor(), Cursor::Pointer, "enabled header action keeps button cursor");

    // Clicking enabled header action invokes its handler without dragging the dialog.
    rt.pointer_down(ax, ay);
    rt.frame(0.016);
    assert_ne!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_up(ax, ay);
    rt.frame(0.032);
    assert_eq!(rt.state.action_clicks, 1);
    assert!(rt.state.moves.is_empty(), "clicking header action does not move dialog");

    // Dragging a disabled header action must NOT start a header drag or show Grab/Grabbing.
    rt.update(|s, _| s.action_disabled = true);
    rt.frame(0.048);
    rt.pointer_move(ax, ay);
    assert_eq!(rt.cursor(), Cursor::NotAllowed, "disabled header action honors disabled cursor");
    rt.pointer_down(ax, ay);
    rt.frame(0.064);
    assert_ne!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_move(ax + 40.0, ay + 25.0);
    rt.frame(0.080);
    rt.pointer_up(ax + 40.0, ay + 25.0);
    rt.frame(0.096);
    assert!(rt.state.moves.is_empty(), "dragging disabled header action does not move dialog");
    assert_eq!(rt.state.at, [0.0, 0.0]);

    // Dragging the title area still moves the dialog normally.
    let (tx, ty) = (header.rect[0] + 24.0, header.rect[1] + 20.0);
    rt.pointer_move(tx, ty);
    assert_eq!(rt.cursor(), Cursor::Grab);
    rt.pointer_down(tx, ty);
    rt.frame(0.112);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_move(tx + 35.0, ty + 15.0);
    rt.frame(0.128);
    rt.pointer_up(tx + 35.0, ty + 15.0);
    rt.frame(0.144);
    assert_eq!(rt.state.at, [35.0, 15.0], "dragging header title still moves dialog");
}
