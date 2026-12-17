use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, Transition, Tx, WheelEvent, el, row, text};

use super::{CLOSE_KEY, ImageZoom, KEY, Preview, PreviewFrame};
use crate::Kit;

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key).unwrap_or_else(|| panic!("missing element {key}")).rect
}

fn center_x(r: [f32; 4]) -> f32 {
    r[0] + r[2] / 2.0
}

fn center_y(r: [f32; 4]) -> f32 {
    r[1] + r[3] / 2.0
}

#[test]
fn zoom_percentage_keeps_the_controls_width_and_positions() {
    struct Bind;
    impl super::controls::ControlsBind for Bind {
        fn close(&self, b: crate::IconButton) -> crate::IconButton { b }
    }
    fn view(level: &u16, _: &mut Cx<u16>) -> El {
        el().w_full().h_full().child(super::controls::ControlsConfig::default()
            .build_row(Some(format!("{level}%")), &Kit::neutral(true), &Bind))
    }
    let mut rt = Runtime::new(72, view, (800.0, 600.0), Env::default());
    rt.frame(0.0);
    let keys = ["image-preview-controls", "image-preview-zoom-level", "image-preview-zoom-in", CLOSE_KEY];
    let before = keys.map(|key| rect_of(&rt, key));
    for percent in [100, 400, 999, 9, 72] {
        rt.update(|s, _| *s = percent);
        rt.frame(0.0);
        let level = format!("{percent}%");
        assert_eq!(keys.map(|key| rect_of(&rt, key)), before, "level {level} must not shift the pill");
        let label = rt.elements().into_iter().find(|e| e.text.as_deref() == Some(&level)).unwrap();
        let button = find_el(&rt, "image-preview-zoom-level").unwrap();
        let text_w = label.text_size.unwrap()[0];
        assert_eq!(button.rect[2], 68.0, "{level}: reserve the full three-digit guard across fonts");
        assert!(text_w + button.inset[0] + button.inset[2] <= button.rect[2],
            "{level}: {text_w} + padding {:?} must fit {}", button.inset, button.rect[2]);
    }
}

fn click_center<S: 'static>(rt: &mut Runtime<S>, key: &str, t: f64) {
    let r = rect_of(rt, key);
    let (x, y) = (center_x(r), center_y(r));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(t);
    rt.pointer_up(x, y);
    rt.frame(t + 0.01);
}

#[test]
fn preview_leading_and_trailing_flank_centred_bar_at_8pt_gap() {
    struct App {
        zoom: ImageZoom,
        leading_w: Option<f32>,
        trailing_w: Option<f32>,
        window: [f32; 2],
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut preview = Preview::new(|s: &mut App| &mut s.zoom, [800.0, 600.0], el().key("picture"));
        if let Some(w) = s.leading_w {
            preview = preview.leading(el().key("counter").size(w, 28.0).fill(k.c.layer_01));
        }
        if let Some(w) = s.trailing_w {
            preview = preview.trailing(el().key("extra").size(w, 24.0).fill(k.c.layer_01));
        }
        el().w_full().h_full().child(preview.build(&s.zoom, &k, s.window, true))
    }

    let cases: &[(Option<f32>, Option<f32>, [f32; 2])] = &[
        (None, None, [1000.0, 700.0]),
        (Some(76.0), None, [1000.0, 700.0]),
        (None, Some(44.0), [1000.0, 700.0]),
        (Some(120.0), Some(36.0), [1000.0, 700.0]),
        // Even when `leading` is wider than its half-window slot, the pill stays centred.
        (Some(260.0), None, [600.0, 500.0]),
    ];

    for &(leading_w, trailing_w, window) in cases {
        let mut rt = Runtime::new(
            App { zoom: ImageZoom::new(), leading_w, trailing_w, window },
            view,
            (window[0], window[1]),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let bar = rect_of(&rt, "image-preview-controls");
        assert!(
            (center_x(bar) - window[0] / 2.0).abs() < 0.5,
            "bar must stay centred in window {window:?} with leading={leading_w:?} trailing={trailing_w:?}: {bar:?}",
        );

        if leading_w.is_some() {
            let leading = rect_of(&rt, "counter");
            let gap = bar[0] - (leading[0] + leading[2]);
            assert!(
                (gap - 8.0).abs() < 0.5,
                "leading right edge must sit 8 pt left of bar (got gap {gap}): leading={leading:?} bar={bar:?}",
            );
            assert!(
                (center_y(leading) - center_y(bar)).abs() < 0.5,
                "leading must vertically centre with bar: leading={leading:?} bar={bar:?}",
            );
        }

        if trailing_w.is_some() {
            let trailing = rect_of(&rt, "extra");
            let gap = trailing[0] - (bar[0] + bar[2]);
            assert!(
                (gap - 8.0).abs() < 0.5,
                "trailing left edge must sit 8 pt right of bar (got gap {gap}): trailing={trailing:?} bar={bar:?}",
            );
            assert!(
                (center_y(trailing) - center_y(bar)).abs() < 0.5,
                "trailing must vertically centre with bar: trailing={trailing:?} bar={bar:?}",
            );
        }
    }
}

#[test]
fn preview_and_frame_bar_fill_override_default_layer_01() {
    struct App {
        zoom: ImageZoom,
        custom: Option<Color>,
        use_frame: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let child = if s.use_frame {
            let mut f = PreviewFrame::<App>::new(el().key("doc").size(300.0, 200.0));
            if let Some(c) = s.custom {
                f = f.bar_fill(c);
            }
            f.build(&k)
        } else {
            let mut p = Preview::new(|s: &mut App| &mut s.zoom, [400.0, 300.0], el().key("pic"));
            if let Some(c) = s.custom {
                p = p.bar_fill(c);
            }
            p.build(&s.zoom, &k, [800.0, 600.0], true)
        };
        el().w_full().h_full().child(child)
    }

    let k = Kit::neutral(true);
    let override_color = Color { r: 0.12, g: 0.24, b: 0.36, a: 0.9 };
    for use_frame in [false, true] {
        for (custom, expected) in [(None, k.c.layer_01), (Some(override_color), override_color)] {
            let mut rt = Runtime::new(
                App { zoom: ImageZoom::new(), custom, use_frame },
                view,
                (800.0, 600.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            let bar = find_el(&rt, "image-preview-controls").expect("controls bar");
            assert_eq!(bar.fill, expected, "use_frame={use_frame} custom={custom:?}");
        }
    }
}

#[test]
fn preview_and_frame_flanking_slots_share_controls_transition() {
    struct App {
        zoom: ImageZoom,
        open: bool,
        use_frame: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut root = el().w_full().h_full().child(
            el().key("open-btn").size(80.0, 32.0).on_press(|s: &mut App| s.open = true),
        );
        if s.open {
            let tr = Transition::offset(0.0, 40.0).combined(Transition::opacity());
            let leading = row().key("counter").size(72.0, 28.0).fill(k.c.layer_01).child(text("3 of 12"));
            let trailing = row().key("badge").size(48.0, 28.0).fill(k.c.layer_01).child(text("HD"));
            let overlay = if s.use_frame {
                PreviewFrame::<App>::new(el().key("doc").size(300.0, 200.0))
                    .controls_transition(tr)
                    .leading(leading)
                    .trailing(trailing)
                    .build(&k)
            } else {
                Preview::new(|s: &mut App| &mut s.zoom, [600.0, 400.0], el().key("pic"))
                    .controls_transition(tr)
                    .leading(leading)
                    .trailing(trailing)
                    .build(&s.zoom, &k, [800.0, 600.0], false)
            };
            root = root.child(overlay);
        }
        root
    }

    for use_frame in [false, true] {
        let mut rt = Runtime::new(
            App { zoom: ImageZoom::new(), open: false, use_frame },
            view,
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        // Trigger open via user press so entrance transitions run.
        click_center(&mut rt, "open-btn", 0.05);
        rt.frame(0.08);

        let bar = find_el(&rt, "image-preview-controls").expect("bar");
        let counter = find_el(&rt, "counter").expect("counter");
        let badge = find_el(&rt, "badge").expect("badge");

        // All three elements must be mid-transition with matching offset and opacity.
        let bar_dy = bar.rect[1] - bar.target[1];
        let counter_dy = counter.rect[1] - counter.target[1];
        let badge_dy = badge.rect[1] - badge.target[1];

        assert!(bar_dy > 1.0, "use_frame={use_frame}: bar must animate from offset, got dy={bar_dy}");
        assert!(
            (counter_dy - bar_dy).abs() < 0.5 && (badge_dy - bar_dy).abs() < 0.5,
            "use_frame={use_frame}: leading/trailing must share controls_transition offset: bar={bar_dy} counter={counter_dy} badge={badge_dy}",
        );
        assert!(bar.opacity < 0.99, "use_frame={use_frame}: bar must fade in, got {}", bar.opacity);
        assert!(
            (counter.opacity - bar.opacity).abs() < 0.05 && (badge.opacity - bar.opacity).abs() < 0.05,
            "use_frame={use_frame}: leading/trailing must share controls_transition opacity: bar={} counter={} badge={}",
            bar.opacity,
            counter.opacity,
            badge.opacity,
        );

        // After settling, all three land on target at full opacity.
        rt.frame(2.0);
        for key in ["image-preview-controls", "counter", "badge"] {
            let e = find_el(&rt, key).expect(key);
            assert!((e.opacity - 1.0).abs() < 1e-2, "{key} settled opacity: {}", e.opacity);
            assert!((e.rect[1] - e.target[1]).abs() < 0.5, "{key} settled rect: {:?} vs {:?}", e.rect, e.target);
        }
    }
}

#[test]
fn preview_click_on_leading_or_bar_stays_open_while_click_beside_leading_closes() {
    struct App {
        zoom: ImageZoom,
        open: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let root = el().w_full().h_full();
        if !s.open {
            return root;
        }
        let preview = Preview::new(|s: &mut App| &mut s.zoom, [400.0, 300.0], el().key("pic"))
            .leading(row().key("counter").size(76.0, 28.0).fill(k.c.layer_01).child(text("3 of 12")))
            .on_close(|s: &mut App, _| s.open = false)
            .build(&s.zoom, &k, [1000.0, 700.0], true);
        root.child(preview)
    }

    let mut rt = Runtime::new(
        App { zoom: ImageZoom::new(), open: true },
        view,
        (1000.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Click on the static leading counter pill: must NOT close the preview.
    click_center(&mut rt, "counter", 0.1);
    assert!(rt.state.open, "clicking leading counter pill must not close preview");

    // Click on the divider inside the zoom bar: must NOT close the preview.
    click_center(&mut rt, "image-preview-divider", 0.2);
    assert!(rt.state.open, "clicking inside zoom bar must not close preview");

    // Click on the empty space to the left of `counter` (in the bottom row's leading slot): MUST close.
    let counter = rect_of(&rt, "counter");
    let (x, y) = (counter[0] - 40.0, center_y(counter));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(0.3);
    rt.pointer_up(x, y);
    rt.frame(0.31);
    assert!(!rt.state.open, "clicking empty space beside leading must close preview");
}

#[test]
fn preview_frame_without_zoom_hosts_arbitrary_content_and_handles_dismissal_and_keys() {
    struct App {
        open: bool,
        custom_keys: u32,
        swallow_escape: bool,
        content_clicks: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let root = el().w_full().h_full();
        if !s.open {
            return root;
        }
        let doc = el()
            .key("doc-card")
            .size(400.0, 300.0)
            .fill(k.c.bg_base)
            .child(
                el().key("inner-btn")
                    .size(80.0, 28.0)
                    .on_press(|s: &mut App| s.content_clicks += 1),
            );
        let frame = PreviewFrame::new(doc)
            .leading(el().key("page-num").size(64.0, 28.0).fill(k.c.layer_01))
            .trailing(el().key("meta").size(48.0, 28.0).fill(k.c.layer_01))
            .close_label("Dismiss")
            .on_close(|s: &mut App, _| s.open = false)
            .on_key(|s: &mut App, ev: &KeyEvent, _| {
                if matches!(ev.key, Key::Right) {
                    s.custom_keys += 1;
                    return true;
                }
                if matches!(ev.key, Key::Escape) && s.swallow_escape {
                    s.swallow_escape = false;
                    return true;
                }
                false
            })
            .build(&k);
        root.child(frame)
    }

    let mut rt = Runtime::new(
        App { open: true, custom_keys: 0, swallow_escape: true, content_clicks: 0 },
        view,
        (1000.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Root uses Preview's KEY, content is centred, and bar has ONLY the close button.
    assert!(find_el(&rt, KEY).is_some(), "PreviewFrame must share KEY");
    let close_el = find_el(&rt, CLOSE_KEY).expect("close button");
    assert_eq!(close_el.label.as_deref(), Some("Dismiss"));
    assert!(find_el(&rt, "image-preview-zoom-out").is_none());
    assert!(find_el(&rt, "image-preview-zoom-level").is_none());
    assert!(find_el(&rt, "image-preview-zoom-in").is_none());
    assert!(find_el(&rt, "image-preview-divider").is_none());

    let doc = rect_of(&rt, "doc-card");
    assert!((center_x(doc) - 500.0).abs() < 0.5 && (center_y(doc) - 350.0).abs() < 0.5, "doc centred: {doc:?}");

    // Close-only pill stays centred with leading/trailing 8 pt away.
    let bar = rect_of(&rt, "image-preview-controls");
    let page = rect_of(&rt, "page-num");
    let meta = rect_of(&rt, "meta");
    assert!((center_x(bar) - 500.0).abs() < 0.5, "close-only bar centred: {bar:?}");
    assert!((bar[0] - (page[0] + page[2]) - 8.0).abs() < 0.5);
    assert!((meta[0] - (bar[0] + bar[2]) - 8.0).abs() < 0.5);

    // Interactive child inside content works without closing.
    click_center(&mut rt, "inner-btn", 0.1);
    assert!(rt.state.open);
    assert_eq!(rt.state.content_clicks, 1);

    // Non-interactive area of content does NOT close and focuses KEY.
    let (cx, cy) = (doc[0] + doc[2] - 20.0, doc[1] + doc[3] - 20.0);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.frame(0.2);
    rt.pointer_up(cx, cy);
    rt.frame(0.21);
    assert!(rt.state.open, "clicking content must not close PreviewFrame");
    assert!(find_el(&rt, KEY).unwrap().focused, "clicking non-interactive content focuses KEY");

    // on_key hears keys before PreviewFrame's Escape.
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.3);
    assert_eq!(rt.state.custom_keys, 1);
    assert!(rt.state.open);

    // First Escape is consumed by on_key; second Escape closes.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.35);
    assert!(rt.state.open, "on_key consumed first Escape");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.4);
    assert!(!rt.state.open, "second Escape closes PreviewFrame");

    // Reopen and verify backdrop click-outside closes.
    rt.update(|s, _| s.open = true);
    rt.frame(0.5);
    assert!(rt.state.open);
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.frame(0.55);
    rt.pointer_up(20.0, 20.0);
    rt.frame(0.56);
    assert!(!rt.state.open, "clicking backdrop outside content closes PreviewFrame");

    // Reopen and verify close button closes.
    rt.update(|s, _| s.open = true);
    rt.frame(0.6);
    click_center(&mut rt, CLOSE_KEY, 0.65);
    assert!(!rt.state.open, "clicking CLOSE_KEY closes PreviewFrame");
}

#[test]
fn preview_frame_with_zoom_wires_buttons_shortcuts_and_labels() {
    struct App {
        open: bool,
        zoom_pct: u32,
        out_count: u32,
        fit_count: u32,
        in_count: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let root = el().w_full().h_full();
        if !s.open {
            return root;
        }
        let frame = PreviewFrame::new(el().key("pdf-page").size(500.0, 600.0).fill(k.c.bg_base))
            .zoom(
                format!("{}%", s.zoom_pct),
                |s: &mut App, _| {
                    s.out_count += 1;
                    s.zoom_pct = s.zoom_pct.saturating_sub(25);
                },
                |s: &mut App, _| {
                    s.fit_count += 1;
                    s.zoom_pct = 100;
                },
                |s: &mut App, _| {
                    s.in_count += 1;
                    s.zoom_pct += 25;
                },
            )
            .labels("Smaller", "Reset", "Larger", "Exit")
            .on_close(|s: &mut App, _| s.open = false)
            .build(&k);
        root.child(frame)
    }

    let mut rt = Runtime::new(
        App { open: true, zoom_pct: 125, out_count: 0, fit_count: 0, in_count: 0 },
        view,
        (1000.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // All four controls + divider exist with expected labels and level text.
    assert_eq!(find_el(&rt, "image-preview-zoom-out").unwrap().label.as_deref(), Some("Smaller"));
    assert_eq!(find_el(&rt, "image-preview-zoom-level").unwrap().label.as_deref(), Some("Reset"));
    assert_eq!(find_el(&rt, "image-preview-zoom-in").unwrap().label.as_deref(), Some("Larger"));
    assert_eq!(find_el(&rt, CLOSE_KEY).unwrap().label.as_deref(), Some("Exit"));
    assert!(find_el(&rt, "image-preview-divider").is_some());
    assert!(
        rt.elements().iter().any(|e| !e.exiting && e.text.as_deref() == Some("125%")),
        "level text must render 125%",
    );

    // Button clicks fire zoom callbacks.
    click_center(&mut rt, "image-preview-zoom-in", 0.1);
    assert_eq!((rt.state.in_count, rt.state.zoom_pct), (1, 150));
    click_center(&mut rt, "image-preview-zoom-out", 0.2);
    assert_eq!((rt.state.out_count, rt.state.zoom_pct), (1, 125));
    click_center(&mut rt, "image-preview-zoom-level", 0.3);
    assert_eq!((rt.state.fit_count, rt.state.zoom_pct), (1, 100));

    // Focus KEY and verify ⌘ +, ⌘ -, ⌘ 0 trigger the same callbacks.
    rt.update(|_, tx| tx.focus(KEY, false));
    rt.frame(0.4);
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Command('+'), mods: cmd });
    rt.frame(0.41);
    assert_eq!((rt.state.in_count, rt.state.zoom_pct), (2, 125));
    rt.key(KeyEvent { key: Key::Command('-'), mods: cmd });
    rt.frame(0.42);
    assert_eq!((rt.state.out_count, rt.state.zoom_pct), (2, 100));
    rt.key(KeyEvent { key: Key::Command('0'), mods: cmd });
    rt.frame(0.43);
    assert_eq!(rt.state.fit_count, 2);

    // Close button closes.
    click_center(&mut rt, CLOSE_KEY, 0.5);
    assert!(!rt.state.open);
}

#[test]
fn preview_frame_preserves_percentage_sizing_and_selectable_text_without_closing() {
    struct App {
        open: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let root = el().w_full().h_full();
        if !s.open {
            return root;
        }
        let doc = rune::col()
            .key("text-sheet")
            .w_full()
            .max_w(600.0)
            .h_full()
            .padding(16.0)
            .fill(k.c.bg_base)
            .child(text("Selectable preview body").key("body-text").selectable(true));
        root.child(PreviewFrame::new(doc).on_close(|s: &mut App, _| s.open = false).build(&k))
    }

    let mut rt = Runtime::new(App { open: true }, view, (1000.0, 700.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // w_full().max_w(600.0).h_full() resolves directly against body (1000 - 24 x 700 - 88 = 976 x 612).
    let sheet = rect_of(&rt, "text-sheet");
    assert!((sheet[2] - 600.0).abs() < 0.5, "sheet width: {sheet:?}");
    assert!((sheet[3] - 612.0).abs() < 0.5, "sheet height: {sheet:?}");
    assert!((center_x(sheet) - 500.0).abs() < 0.5, "sheet centred: {sheet:?}");

    // Clicking selectable text inside content must not close the preview.
    click_center(&mut rt, "body-text", 0.1);
    assert!(rt.state.open, "clicking selectable text must not close PreviewFrame");

    // Clicking backdrop left of the 600 pt sheet closes the preview.
    rt.pointer_move(50.0, 350.0);
    rt.pointer_down(50.0, 350.0);
    rt.frame(0.2);
    rt.pointer_up(50.0, 350.0);
    rt.frame(0.21);
    assert!(!rt.state.open, "clicking backdrop left of sheet closes PreviewFrame");
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn collect_buttons<'a>(v: &'a rune::rune_json::Value, out: &mut Vec<&'a rune::rune_json::Value>) {
    if matches!(v.get("role").and_then(|r| r.as_str()), Some("button" | "default-button")) {
        out.push(v);
    }
    if let Some(children) = v.get("children").and_then(|c| c.as_array()) {
        for child in children {
            collect_buttons(child, out);
        }
    }
}

fn has_action(node: &rune::rune_json::Value, action: &str) -> bool {
    node.get("actions")
        .and_then(|a| a.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(action)))
}

fn click_point<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32, t: f64) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(t);
    rt.pointer_up(x, y);
    rt.frame(t + 0.01);
}

#[test]
fn preview_controls_bar_and_flanks_expose_no_unnamed_buttons_and_block_backdrop_clicks() {
    struct App {
        zoom: ImageZoom,
        open: bool,
        downloads: u32,
        with_flanks: bool,
        web_focus: bool,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        cx.press_cursor(rune::Cursor::Pointer);
        if s.web_focus {
            cx.web_focus();
        }
        let k = Kit::neutral(true);
        let root = el().w_full().h_full();
        if !s.open {
            return root;
        }
        let mut preview = Preview::new(
            |s: &mut App| &mut s.zoom,
            [100.0, 100.0],
            el().size(100.0, 100.0),
        )
        .on_close(|s: &mut App, _| s.open = false);
        if s.with_flanks {
            preview = preview
                .leading(
                    row()
                        .key("counter")
                        .size(76.0, 28.0)
                        .fill(k.c.layer_01)
                        .child(text("3 of 12")),
                )
                .trailing(
                    crate::Button::new("Download")
                        .on_press(|s: &mut App, _: &mut Tx| s.downloads += 1)
                        .build(&k)
                        .key("download-btn"),
                );
        }
        root.child(preview.build(&s.zoom, &k, [800.0, 600.0], true))
    }

    let expected_zoom_out = rune::labels::label(rune::Label::ZoomOut);
    let expected_fit = rune::labels::label(rune::Label::ZoomToFit);
    let expected_zoom_in = rune::labels::label(rune::Label::ZoomIn);
    let expected_close = rune::labels::label(rune::Label::Close);

    for (with_flanks, web_focus) in [(false, false), (true, false), (true, true)] {
        let mut rt = Runtime::new(
            App { zoom: ImageZoom::new(), open: true, downloads: 0, with_flanks, web_focus },
            view,
            (800.0, 600.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);

        let tree = rt.accessibility_json();
        let controls = find_a11y(&tree, "image-preview-controls")
            .expect("image-preview-controls must remain in AccessKit tree");
        assert_eq!(
            controls["role"], "group",
            "with_flanks={with_flanks} web_focus={web_focus}: controls bar must be a group, not a button: {controls}",
        );
        assert!(
            controls.get("actions").is_none(),
            "with_flanks={with_flanks} web_focus={web_focus}: controls bar must not expose click/focus actions: {controls}",
        );

        let mut buttons = Vec::new();
        collect_buttons(&tree, &mut buttons);
        for btn in &buttons {
            let name = btn.get("name").and_then(|n| n.as_str()).unwrap_or("");
            assert!(
                !name.trim().is_empty(),
                "with_flanks={with_flanks} web_focus={web_focus}: found unnamed button in Preview: {btn}",
            );
        }
        let expected_count = if with_flanks { 5 } else { 4 };
        assert_eq!(
            buttons.len(),
            expected_count,
            "with_flanks={with_flanks} web_focus={web_focus}: unexpected button nodes: {buttons:?}",
        );

        for (key, expected_name) in [
            ("image-preview-zoom-out", expected_zoom_out.as_str()),
            ("image-preview-zoom-level", expected_fit.as_str()),
            ("image-preview-zoom-in", expected_zoom_in.as_str()),
            (CLOSE_KEY, expected_close.as_str()),
        ] {
            let btn = find_a11y(controls, key)
                .unwrap_or_else(|| panic!("missing accessible button {key} inside controls: {controls}"));
            assert_eq!(btn["role"], "button");
            assert_eq!(btn["name"], expected_name);
            assert!(has_action(btn, "click"), "{key} must expose click action");
        }

        // Hovering and clicking the 2 pt gap between buttons, left bar padding, and divider must
        // neither show a pointer cursor nor dismiss the preview.
        let bar_r = rect_of(&rt, "image-preview-controls");
        let out_r = rect_of(&rt, "image-preview-zoom-out");
        let level_r = rect_of(&rt, "image-preview-zoom-level");
        assert!(out_r[0] + out_r[2] < level_r[0], "expected gap between zoom-out and zoom-level");
        let gap_x = (out_r[0] + out_r[2] + level_r[0]) / 2.0;
        let gap_y = center_y(bar_r);
        rt.pointer_move(gap_x, gap_y);
        assert_eq!(rt.cursor(), rune::Cursor::Default, "bar gap must not inherit press_cursor");
        click_point(&mut rt, gap_x, gap_y, 0.1);
        assert!(rt.state.open, "clicking gap between zoom buttons must not close preview");

        click_point(&mut rt, bar_r[0] + 0.5, gap_y, 0.2);
        assert!(rt.state.open, "clicking controls bar padding must not close preview");

        click_center(&mut rt, "image-preview-divider", 0.3);
        assert!(rt.state.open, "clicking divider inside zoom bar must not close preview");

        if with_flanks {
            let dl = find_a11y(&tree, "download-btn").expect("trailing interactive button");
            assert_eq!(dl["role"], "button");
            assert_eq!(dl["name"], "Download");
            click_center(&mut rt, "counter", 0.35);
            assert!(rt.state.open, "clicking static leading badge must not close preview");
            click_center(&mut rt, "download-btn", 0.4);
            assert!(rt.state.open, "clicking trailing button must not close preview");
            assert_eq!(rt.state.downloads, 1, "trailing button click must fire its handler");

            // Web a11y mirror exposes the trailing button and must not promote the static
            // leading badge into a button.
            let web_items: Vec<rune::rune_json::Value> =
                rune::rune_json::parse_owned(&rt.a11y_json()).expect("valid web a11y json").into_array().expect("json array");
            assert!(
                web_items.iter().any(|item| {
                    item.get("k").and_then(|k| k.as_str()) == Some("button")
                        && item.get("t").and_then(|t| t.as_str()) == Some("Download")
                }),
                "expected trailing Download button in web a11y mirror: {web_items:?}",
            );
            assert!(
                !web_items.iter().any(|item| {
                    item.get("k").and_then(|k| k.as_str()) == Some("button")
                        && item.get("t").and_then(|t| t.as_str()) == Some("3 of 12")
                }),
                "static leading badge must not mirror as a button: {web_items:?}",
            );
        }

        // Real zoom button still works without dismissing.
        let before_level = rt.state.zoom.level();
        click_center(&mut rt, "image-preview-zoom-in", 0.5);
        assert!(rt.state.open);
        assert!(rt.state.zoom.level() > before_level, "zoom-in button must remain clickable");

        // Pressing the backdrop outside the bar still closes the preview.
        click_point(&mut rt, 20.0, 20.0, 0.6);
        assert!(!rt.state.open, "clicking backdrop outside controls must close preview");
    }
}

#[test]
fn preview_frame_controls_and_backdrop_expose_no_unnamed_buttons() {
    struct App {
        open: bool,
        zoom_pct: u32,
    }

    fn view(s: &App, cx: &mut Cx<App>) -> El {
        cx.web_focus();
        let k = Kit::neutral(true);
        let root = el().w_full().h_full();
        if !s.open {
            return root;
        }
        let frame = PreviewFrame::new(el().key("doc").size(320.0, 200.0).fill(k.c.bg_base))
            .zoom(
                format!("{}%", s.zoom_pct),
                |s: &mut App, _| s.zoom_pct = s.zoom_pct.saturating_sub(25),
                |s: &mut App, _| s.zoom_pct = 100,
                |s: &mut App, _| s.zoom_pct += 25,
            )
            .leading(row().key("page-badge").size(64.0, 28.0).fill(k.c.layer_01).child(text("1 / 4")))
            .trailing(row().key("kind-badge").size(48.0, 28.0).fill(k.c.layer_01).child(text("PDF")))
            .on_close(|s: &mut App, _| s.open = false)
            .build(&k);
        root.child(frame)
    }

    let mut rt = Runtime::new(
        App { open: true, zoom_pct: 100 },
        view,
        (900.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let controls = find_a11y(&tree, "image-preview-controls").expect("controls bar");
    assert_eq!(controls["role"], "group");
    assert!(controls.get("actions").is_none());

    let backdrop = find_a11y(&tree, "image-preview-backdrop").expect("backdrop node");
    assert_eq!(backdrop["role"], "group", "backdrop scrim must stay a group, not an unnamed button: {backdrop}");

    let mut buttons = Vec::new();
    collect_buttons(&tree, &mut buttons);
    assert_eq!(buttons.len(), 4, "expected only the 4 real bar buttons: {buttons:?}");
    for btn in &buttons {
        let name = btn.get("name").and_then(|n| n.as_str()).unwrap_or("");
        assert!(!name.trim().is_empty(), "unnamed button in PreviewFrame: {btn}");
    }

    // Gap inside bar and static flanking badges block backdrop dismissal.
    let bar_r = rect_of(&rt, "image-preview-controls");
    let out_r = rect_of(&rt, "image-preview-zoom-out");
    let level_r = rect_of(&rt, "image-preview-zoom-level");
    click_point(&mut rt, (out_r[0] + out_r[2] + level_r[0]) / 2.0, center_y(bar_r), 0.1);
    assert!(rt.state.open, "clicking gap in PreviewFrame controls must not close");
    click_center(&mut rt, "page-badge", 0.2);
    assert!(rt.state.open, "clicking leading badge in PreviewFrame must not close");
    click_center(&mut rt, "kind-badge", 0.3);
    assert!(rt.state.open, "clicking trailing badge in PreviewFrame must not close");

    // Clicking the backdrop itself still closes PreviewFrame.
    click_point(&mut rt, 20.0, 20.0, 0.4);
    assert!(!rt.state.open, "clicking backdrop must close PreviewFrame");
}

#[test]
fn ctrl_option_wheel_pans_preview_while_ctrl_and_cmd_wheel_zoom() {
    let mut z = ImageZoom::new();
    let (body, _) = z.measure([800.0, 600.0], [1600.0, 1200.0], 56.0);
    let (cx, cy) = (body[2] / 2.0, body[3] / 2.0);
    let mut tx = Tx::default();
    z.follow(super::math::ZoomView { scale: 2.0, x: 0.0, y: 0.0 }, &mut tx);

    let plain = Mods::default();
    let ctrl_alt = Mods { ctrl: true, alt: true, ..plain };
    let cmd_alt = Mods { cmd: true, alt: true, ..plain };
    let ctrl = Mods { ctrl: true, ..plain };
    let cmd = Mods { cmd: true, ..plain };

    // Ctrl+Option+wheel and Cmd+Option+wheel pan without changing scale.
    assert!(z.wheel(WheelEvent::new(30.0, -20.0).at(cx, cy).mods(ctrl_alt), &mut tx));
    assert!((z.view().scale - 2.0).abs() < 1e-5, "Ctrl+Option+wheel must not zoom: {:?}", z.view());
    assert!((z.view().x - 30.0).abs() < 1e-4 && (z.view().y - (-20.0)).abs() < 1e-4);

    assert!(z.wheel(WheelEvent::new(-10.0, 5.0).at(cx, cy).mods(cmd_alt), &mut tx));
    assert!((z.view().scale - 2.0).abs() < 1e-5, "Cmd+Option+wheel must not zoom: {:?}", z.view());
    assert!((z.view().x - 20.0).abs() < 1e-4 && (z.view().y - (-15.0)).abs() < 1e-4);

    // Plain Ctrl+wheel and Cmd+wheel still zoom.
    assert!(z.wheel(WheelEvent::new(0.0, 10.0).at(cx, cy).mods(ctrl), &mut tx));
    assert!((z.view().scale - 2.0 * 0.1f32.exp()).abs() < 1e-4, "Ctrl+wheel must zoom: {:?}", z.view());

    assert!(z.wheel(WheelEvent::new(0.0, -10.0).at(cx, cy).mods(cmd), &mut tx));
    assert!((z.view().scale - 2.0).abs() < 1e-4, "Cmd+wheel must zoom: {:?}", z.view());
}
