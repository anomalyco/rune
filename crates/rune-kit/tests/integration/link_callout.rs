use rune::{Cursor, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, el, row, text};
use rune::color::hex;
use rune_kit::{
    Button, Callout, CalloutVariant, ControlSize, Kit, Link, LinkUnderline, LinkVariant, PaletteSeed, State, glyphs,
};

fn elem<'a>(els: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing key {key:?}"))
}

fn by_path<'a>(els: &'a [rune::ElementInfo], suffix: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing path ending with {suffix:?} in {:?}", els.iter().map(|e| &e.path).collect::<Vec<_>>()))
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

#[test]
fn link_defaults_cursor_hover_underline_keyboard_and_href() {
    #[derive(Default)]
    struct App {
        presses: usize,
        tx_presses: usize,
        override_presses: usize,
        disabled_presses: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(360.0)
            .padding(12.0)
            .gap(10.0)
            .child(
                Link::new("See all")
                    .trailing_icon(&glyphs::ARROW_RIGHT)
                    .help("Show every item")
                    .on_press(|s: &mut App| s.presses += 1)
                    .build(&k)
                    .key("see-all"),
            )
            .child(
                Link::new("Docs")
                    .leading_icon(&glyphs::FILE_TEXT)
                    .href("https://example.com/docs")
                    .build(&k)
                    .key("docs"),
            )
            .child(
                Link::new("Override")
                    .href("https://example.com/ignored")
                    .on_press(|s: &mut App, _: &mut Tx| s.override_presses += 1)
                    .build(&k)
                    .key("override"),
            )
            .child(
                Link::new("Tx action")
                    .variant(LinkVariant::Muted)
                    .underline(LinkUnderline::Always)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut App, _: &mut Tx| s.tx_presses += 1)
                    .build(&k)
                    .key("tx-link"),
            )
            .child(
                Link::new("No line")
                    .variant(LinkVariant::Danger)
                    .underline(LinkUnderline::None)
                    .build(&k)
                    .key("no-line"),
            )
            .child(
                Link::new("Forced hover")
                    .variant(LinkVariant::Muted)
                    .state(State::Hover)
                    .build(&k)
                    .key("forced-hover"),
            )
            .child(
                Link::new("Disabled")
                    .href("https://example.com/disabled")
                    .disabled(true)
                    .on_press(|s: &mut App| s.disabled_presses += 1)
                    .build(&k)
                    .key("disabled-link"),
            )
    }

    let k = Kit::neutral(true);
    let mut rt = Runtime::new(App::default(), view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);

    let els = rt.elements();
    let see_all = elem(&els, "see-all");
    assert_eq!(see_all.role, "link");
    assert_eq!(see_all.label.as_deref(), Some("See all"));
    let see_all_label = by_path(&els, "see-all/label-wrap/label");
    assert_eq!(see_all_label.text_color, Some(k.c.text_accent));
    let see_all_icon = by_path(&els, "see-all/trailing");
    assert_eq!(see_all_icon.text_color, Some(k.c.icon_accent));
    assert!(see_all_icon.rect[0] > see_all_label.rect[0], "trailing icon sits to the right in LTR");

    // Hover underline starts hidden at rest, lights up on hover, and clears on leave.
    let ul = by_path(&els, "see-all/label-wrap/underline");
    assert!(ul.opacity < 0.05, "underline hidden at rest, got {}", ul.opacity);
    let (sx, sy) = rt.find("see-all").unwrap();
    rt.pointer_move(sx, sy);
    settle(&mut rt);
    assert_eq!(rt.cursor(), Cursor::Pointer, "enabled Link shows Cursor::Pointer");
    let els_hovered = rt.elements();
    let ul_hovered = by_path(&els_hovered, "see-all/label-wrap/underline");
    assert!(ul_hovered.opacity > 0.95, "underline visible on hover, got {}", ul_hovered.opacity);
    rt.pointer_leave();
    settle(&mut rt);
    let els_left = rt.elements();
    let ul_left = by_path(&els_left, "see-all/label-wrap/underline");
    assert!(ul_left.opacity < 0.05, "underline hides after pointer leaves, got {}", ul_left.opacity);

    // Pointer click activates on_press.
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1);

    // Keyboard focus activates on Enter (without Cx::press_on_return) and Space.
    rt.update(|_, tx| tx.focus("see-all", true));
    settle(&mut rt);
    let els_focused = rt.elements();
    let ul_focused = by_path(&els_focused, "see-all/label-wrap/underline");
    assert!(ul_focused.opacity > 0.95, "underline visible on keyboard focus, got {}", ul_focused.opacity);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.presses, 2, "focused Link activates on Enter");
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.presses, 3, "focused Link activates on Space");

    // Href link opens URL on click; leading icon sits before label.
    let docs_label = by_path(&els, "docs/label-wrap/label");
    let docs_icon = by_path(&els, "docs/leading");
    assert!(docs_icon.rect[0] < docs_label.rect[0], "leading icon sits to the left in LTR");
    let (dx, dy) = rt.find("docs").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.0);
    assert_eq!(rt.take_url_requests(), vec!["https://example.com/docs"]);

    // Href + on_press_tx runs custom handler instead of opening URL.
    let (ox, oy) = rt.find("override").unwrap();
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(0.0);
    assert_eq!(rt.state.override_presses, 1);
    assert!(rt.take_url_requests().is_empty());

    // on_press_tx fires, LinkUnderline::Always uses span underline (no hover bar), LinkUnderline::None has no bar.
    let (tx_x, tx_y) = rt.find("tx-link").unwrap();
    rt.pointer_down(tx_x, tx_y);
    rt.pointer_up(tx_x, tx_y);
    rt.frame(0.0);
    assert_eq!(rt.state.tx_presses, 1);
    assert!(!els.iter().any(|e| e.path.ends_with("tx-link/label-wrap/underline")));
    assert!(!els.iter().any(|e| e.path.ends_with("no-line/label-wrap/underline")));
    assert_eq!(by_path(&els, "no-line/label-wrap/label").text_color, Some(k.c.danger.fg));

    // Forced State::Hover on Muted brightens to text_base and shows underline at full opacity.
    assert_eq!(by_path(&els, "forced-hover/label-wrap/label").text_color, Some(k.c.text_base));
    assert!((by_path(&els, "forced-hover/label-wrap/underline").opacity - 1.0).abs() < 0.01);

    // Disabled Link drops press + href, dims via layer_opacity, is unfocusable, and does not show Pointer.
    let dis = elem(&els, "disabled-link");
    assert_eq!(dis.role, "link");
    assert!(!els.iter().any(|e| e.path.ends_with("disabled-link/label-wrap/underline")));
    rt.update(|_, tx| tx.focus("disabled-link", true));
    rt.frame(0.0);
    assert!(!elem(&rt.elements(), "disabled-link").focused, "disabled Link cannot take focus");
    let (dis_x, dis_y) = rt.find("disabled-link").unwrap();
    rt.pointer_move(dis_x, dis_y);
    assert_ne!(rt.cursor(), Cursor::Pointer, "disabled Link must not force Cursor::Pointer");
    rt.pointer_down(dis_x, dis_y);
    rt.pointer_up(dis_x, dis_y);
    rt.frame(0.0);
    assert_eq!(rt.state.disabled_presses, 0);
    assert!(rt.take_url_requests().is_empty());
}

#[test]
fn link_rtl_reverses_leading_and_trailing_icons() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w(300.0).dir(Direction::Rtl).child(
            Link::new("المزيد")
                .leading_icon(&glyphs::FILE_TEXT)
                .trailing_icon(&glyphs::ARROW_RIGHT)
                .build(&k)
                .key("rtl-link"),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let leading = by_path(&els, "rtl-link/leading");
    let label = by_path(&els, "rtl-link/label-wrap/label");
    let trailing = by_path(&els, "rtl-link/trailing");
    assert!(leading.rect[0] > label.rect[0], "leading icon sits on the right in RTL");
    assert!(label.rect[0] > trailing.rect[0], "trailing icon sits on the left in RTL");
}

#[test]
fn callout_variants_read_state_colors_and_support_slots_and_dismiss() {
    #[derive(Default)]
    struct App {
        closed: usize,
        closed_tx: usize,
    }

    fn seed() -> PaletteSeed {
        PaletteSeed {
            bg: hex("#14171c").unwrap(),
            fg: hex("#f2f5fa").unwrap(),
            accent: hex("#408cf2").unwrap(),
        }
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::from_palette(seed());
        col().w_full().h_full().child(
            col()
                .w(280.0)
                .padding(8.0)
                .gap(8.0)
                .child(
                    Callout::info()
                        .title("Heads up")
                        .description("A longer informational banner body that wraps cleanly inside narrow inspector panes.")
                        .build(&k)
                        .key("c-info"),
                )
                .child(
                    Callout::warning()
                        .title("Quota low")
                        .description("Only 5% remaining.")
                        .on_close(|s: &mut App| s.closed += 1)
                        .build(&k)
                        .key("c-warn"),
                )
                .child(
                    Callout::danger()
                        .role("alert")
                        .title("Sync failed")
                        .description("Check your credentials.")
                        .action(Button::new("Retry").build(&k).key("retry"))
                        .on_close_tx(|s: &mut App, _| s.closed_tx += 1)
                        .build(&k)
                        .key("c-danger"),
                )
                .child(
                    Callout::success()
                        .title("Published")
                        .hide_icon()
                        .trailing(Link::new("View").build(&k).key("view-link"))
                        .build(&k)
                        .key("c-success"),
                )
                .child(
                    Callout::neutral()
                        .description("Neutral banner without default icon.")
                        .child(row().child(text("Custom child").key("custom-child")))
                        .build(&k)
                        .key("c-neutral"),
                )
                .child(
                    Callout::neutral()
                        .leading(el().size(12.0, 12.0).key("custom-lead"))
                        .description("With custom leading slot.")
                        .build(&k)
                        .key("c-custom-lead"),
                ),
        )
    }

    let k = Kit::from_palette(seed());
    let mut rt = Runtime::new(App::default(), view, (320.0, 640.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let els = rt.elements();

    let expected = [
        ("c-info", CalloutVariant::Info, k.c.info.bg, k.c.info.border, k.c.info.fg, Some(k.c.info.icon)),
        ("c-warn", CalloutVariant::Warning, k.c.warning.bg, k.c.warning.border, k.c.warning.fg, Some(k.c.warning.icon)),
        ("c-danger", CalloutVariant::Danger, k.c.danger.bg, k.c.danger.border, k.c.danger.fg, Some(k.c.danger.icon)),
        ("c-success", CalloutVariant::Success, k.c.success.bg, k.c.success.border, k.c.success.fg, None),
        ("c-neutral", CalloutVariant::Neutral, k.c.layer_02, k.c.border_base, k.c.text_base, None),
    ];

    for (key, variant, fill, border, title_fg, icon_color) in expected {
        let root = elem(&els, key);
        assert_eq!(root.fill, fill, "{variant:?} fill");
        assert_eq!(root.border_color, Some(border), "{variant:?} border");
        assert!(root.rect[2] <= 264.5, "{variant:?} stays within container width: {:?}", root.rect);
        if let Some(ic) = icon_color {
            let icon_box = by_path(&els, &format!("{key}/icon"));
            assert!(icon_box.rect[2] >= 15.5, "{variant:?} icon slot laid out");
            let glyph = els
                .iter()
                .find(|e| e.path.starts_with(&format!("{}/", icon_box.path)))
                .expect("glyph inside icon slot");
            assert_eq!(glyph.text_color, Some(ic), "{variant:?} icon colour");
        } else {
            assert!(
                !els.iter().any(|e| e.path.ends_with(&format!("{key}/icon"))),
                "{variant:?} ({key}) should omit default icon"
            );
        }
        if let Some(title) = els.iter().find(|e| e.path.ends_with(&format!("{key}/body/title"))) {
            assert_eq!(title.text_color, Some(title_fg), "{variant:?} title colour");
        }
        if let Some(desc) = els.iter().find(|e| e.path.ends_with(&format!("{key}/body/description"))) {
            assert_eq!(desc.text_color, Some(k.c.text_base), "{variant:?} description ink");
        }
    }

    // Roles: default "note", overridden "alert" on c-danger.
    assert_eq!(elem(&els, "c-info").role, "note");
    assert_eq!(elem(&els, "c-danger").role, "alert");

    // Wrapped description expands vertically beyond a single 20pt line.
    let info_desc = by_path(&els, "c-info/body/description");
    assert!(info_desc.rect[3] > 25.0, "description wraps to multiple lines: {:?}", info_desc.rect);

    // Custom body child, action, trailing, and custom leading mounted.
    assert!(els.iter().any(|e| e.key.as_deref() == Some("custom-child")));
    assert!(els.iter().any(|e| e.key.as_deref() == Some("retry")));
    assert!(els.iter().any(|e| e.key.as_deref() == Some("view-link")));
    assert!(els.iter().any(|e| e.key.as_deref() == Some("custom-lead")));

    // Clicking on_close and on_close_tx dismiss buttons fires their callbacks.
    let warn_close = by_path(&els, "c-warn/close");
    let (wx, wy) = (warn_close.rect[0] + warn_close.rect[2] * 0.5, warn_close.rect[1] + warn_close.rect[3] * 0.5);
    rt.pointer_down(wx, wy);
    rt.pointer_up(wx, wy);
    rt.frame(0.0);
    assert_eq!(rt.state.closed, 1);

    let danger_close = by_path(&els, "c-danger/close");
    let (dx, dy) = (danger_close.rect[0] + danger_close.rect[2] * 0.5, danger_close.rect[1] + danger_close.rect[3] * 0.5);
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.0);
    assert_eq!(rt.state.closed_tx, 1);
}

#[test]
fn callout_rtl_places_icon_on_start_and_close_on_end() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(false);
        col().w(300.0).dir(Direction::Rtl).child(
            Callout::info()
                .title("ملاحظة")
                .description("نص التنبيه")
                .closable()
                .build(&k)
                .key("rtl-callout"),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let icon_box = by_path(&els, "rtl-callout/icon");
    let body = by_path(&els, "rtl-callout/body");
    let close = by_path(&els, "rtl-callout/close");
    assert!(icon_box.rect[0] > body.rect[0], "icon sits on right (start) in RTL");
    assert!(body.rect[0] > close.rect[0], "close sits on left (end) in RTL");
}
