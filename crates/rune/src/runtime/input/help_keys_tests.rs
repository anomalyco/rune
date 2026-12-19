use std::borrow::Cow;

use crate::{Color, Cx, El, Env, HelpKey, HelpLook, Icon, Runtime, TextStyle, el};

const BOX_ICON: Icon = Icon {
    name: "test-box-key",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};

const ALT_ICON: Icon = Icon {
    name: "test-alt-key",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" fill="currentColor"/>"#,
};

const CAP_FILL: Color = Color { r: 0.25, g: 0.35, b: 0.45, a: 1.0 };
const CAP_INK: Color = Color { r: 0.9, g: 0.92, b: 0.95, a: 1.0 };

fn open_tip<S>(rt: &mut Runtime<S>, x: f32, y: f32) -> Option<(String, [f32; 4])> {
    rt.frame(0.0);
    rt.pointer_move(x, y);
    rt.frame(0.01);
    rt.frame(1.0);
    rt.help_tooltip().map(|(t, r)| (t.to_owned(), r))
}

fn keycap_rects(rt: &Runtime<impl Sized>, fill: Color) -> Vec<[f32; 4]> {
    let want = super::premul(fill, 1.0, rt.core().paint.srgb_blend);
    rt.instances
        .iter()
        .filter(|inst| {
            inst.kind() == Some(crate::render::Kind::Rect)
                && (0..4).all(|k| (inst.fill[k] - want[k]).abs() < 1e-3)
        })
        .map(|inst| inst.rect)
        .collect()
}

fn glyphs_inside(rt: &Runtime<impl Sized>, r: [f32; 4]) -> Vec<[f32; 4]> {
    rt.instances
        .iter()
        .filter(|inst| {
            inst.kind() == Some(crate::render::Kind::Glyph)
                && inst.rect[0] >= r[0] - 2.0
                && inst.rect[1] >= r[1] - 2.0
                && inst.rect[0] + inst.rect[2] <= r[0] + r[2] + 2.0
                && inst.rect[1] + inst.rect[3] <= r[1] + r[3] + 2.0
        })
        .map(|inst| inst.rect)
        .collect()
}

#[test]
fn builtin_modifier_icons_rasterize_without_any_fonts() {
    // Empty font list: proves icon rasterization does not depend on any font glyph.
    let mut text = crate::text::TextSystem::new(&[], ("", ""));
    for sym in ["⌘", "⇧", "⌥", "⌃"] {
        let icon = HelpKey::modifier_icon(sym).unwrap_or_else(|| panic!("missing icon for {sym}"));
        let q = text.icon_quad(icon, 16, [0.0, 0.0]).unwrap_or_else(|| panic!("empty raster for {sym}"));
        assert_eq!(q.rect[2], 16.0);
        assert_eq!(q.rect[3], 16.0);
    }
    assert!(HelpKey::modifier_icon("K").is_none());
}

#[test]
fn help_keys_supports_strings_and_icon_keys_with_accessible_labels() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(
            HelpLook::system(true)
                .keycaps(CAP_FILL, CAP_INK, TextStyle::new(11.0, 500.0).lh(11.0), false)
                .keycap_shape(16.0, 4.0, 3.0, 2.0, 6.0),
        );
        el().w_full().h_full()
            .child(
                el().key("cmd")
                    .size(40.0, 20.0)
                    .pin(Some(20.0), Some(20.0), None, None)
                    .help("Search")
                    .help_keys([HelpKey::cmd(), HelpKey::text("K")]),
            )
            .child(
                el().key("labelled")
                    .size(40.0, 20.0)
                    .pin(Some(80.0), Some(20.0), None, None)
                    .help("Palette")
                    .help_keys([HelpKey::icon(&BOX_ICON, "Command").size(10.0), "P".into()]),
            )
            .child(
                el().key("legacy")
                    .size(40.0, 20.0)
                    .pin(Some(140.0), Some(20.0), None, None)
                    .help("Strings")
                    .help_keys(["Ctrl", "Shift", "R"]),
            )
            .child(
                el().key("owned")
                    .size(40.0, 20.0)
                    .pin(Some(200.0), Some(20.0), None, None)
                    .help("Owned")
                    .help_keys([String::from("Alt"), String::from("F")]),
            )
            .child(
                el().key("cow")
                    .size(40.0, 20.0)
                    .pin(Some(260.0), Some(20.0), None, None)
                    .help("Cow")
                    .help_keys([Cow::Borrowed("Esc")]),
            )
            .child(
                el().key("chars")
                    .size(40.0, 20.0)
                    .pin(Some(20.0), Some(60.0), None, None)
                    .help("Char")
                    .help_keys(['G']),
            )
    }

    let mut rt = Runtime::new((), view, (360.0, 240.0), Env::new(true, 1.0));
    let (tip, _) = open_tip(&mut rt, 30.0, 30.0).expect("cmd tooltip");
    assert_eq!(tip, "Search ⌘ K");

    // Two keycaps drawn; first is a 16x16 square holding the 11x11 Command icon quad.
    let caps = keycap_rects(&rt, CAP_FILL);
    assert_eq!(caps.len(), 2, "two keycaps: {caps:?}");
    assert_eq!([caps[0][2], caps[0][3]], [16.0, 16.0], "icon keycap is square");
    let first_glyphs = glyphs_inside(&rt, caps[0]);
    assert_eq!(first_glyphs.len(), 1, "one vector icon quad inside Command keycap: {first_glyphs:?}");
    assert_eq!([first_glyphs[0][2], first_glyphs[0][3]], [11.0, 11.0], "default icon size matches font.size.min(height)");

    // Element tree and accessibility tree both read the keys after the text.
    let els = rt.elements();
    let el_help = |k: &str| els.iter().find(|e| e.key.as_deref() == Some(k)).unwrap().help.clone();
    assert_eq!(el_help("cmd").as_deref(), Some("Search ⌘ K"));
    assert_eq!(el_help("labelled").as_deref(), Some("Palette Command P"));
    assert_eq!(el_help("legacy").as_deref(), Some("Strings Ctrl Shift R"));
    assert_eq!(el_help("owned").as_deref(), Some("Owned Alt F"));
    assert_eq!(el_help("cow").as_deref(), Some("Cow Esc"));
    assert_eq!(el_help("chars").as_deref(), Some("Char G"));

    let tree = rt.accessibility_tree();
    let (_, cmd_a11y) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("cmd")).unwrap();
    assert_eq!(cmd_a11y.label(), Some("Search ⌘ K"));
    assert_eq!(cmd_a11y.description(), None);

    // Custom per-key icon size (10 pt) applies to the second button's icon keycap.
    rt.pointer_move(90.0, 30.0);
    rt.frame(1.1);
    rt.frame(2.2);
    let (tip2, _) = rt.help_tooltip().expect("labelled tooltip");
    assert_eq!(tip2, "Palette Command P");
    let caps2 = keycap_rects(&rt, CAP_FILL);
    assert_eq!(caps2.len(), 2);
    let icon_glyphs = glyphs_inside(&rt, caps2[0]);
    assert_eq!(icon_glyphs.len(), 1);
    assert_eq!([icon_glyphs[0][2], icon_glyphs[0][3]], [10.0, 10.0], "HelpKey::size overrides icon size");
}

#[test]
fn icon_key_with_empty_label_draws_icon_without_extra_spaces_in_text() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(
            HelpLook::system(true)
                .keycaps(CAP_FILL, Color::WHITE, TextStyle::new(11.0, 500.0).lh(11.0), false)
                .keycap_shape(16.0, 4.0, 3.0, 2.0, 6.0),
        );
        el().w_full().h_full().child(
            el().key("btn")
                .size(40.0, 20.0)
                .pin(Some(20.0), Some(20.0), None, None)
                .help("Search")
                .help_keys([HelpKey::icon(&BOX_ICON, ""), HelpKey::text("K")]),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    let (tip, _) = open_tip(&mut rt, 30.0, 30.0).expect("tooltip");
    assert_eq!(tip, "Search K", "empty icon label produces no double space");
    assert_eq!(rt.elements().iter().find(|e| e.key.as_deref() == Some("btn")).unwrap().help.as_deref(), Some("Search K"));

    let caps = keycap_rects(&rt, CAP_FILL);
    assert_eq!(caps.len(), 2, "icon keycap still draws even with empty label");
    assert_eq!(glyphs_inside(&rt, caps[0]).len(), 1);
}

#[test]
fn help_look_keycap_icon_resolves_strings_before_upper_and_yields_to_explicit_icon() {
    fn resolve(label: &str) -> Option<&'static Icon> {
        match label {
            "cmd" => Some(&BOX_ICON),
            other => HelpKey::modifier_icon(other),
        }
    }

    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(
            HelpLook::system(true)
                .keycaps(CAP_FILL, Color::WHITE, TextStyle::new(11.0, 500.0).lh(11.0), true)
                .keycap_shape(16.0, 4.0, 3.0, 2.0, 6.0)
                .keycap_icon(resolve)
                .keycap_icon_size(12.0),
        );
        el().w_full().h_full()
            .child(
                el().key("resolved")
                    .size(40.0, 20.0)
                    .pin(Some(20.0), Some(20.0), None, None)
                    .help("Open")
                    .help_keys(["cmd", "⌘", "k"]),
            )
            .child(
                el().key("override")
                    .size(40.0, 20.0)
                    .pin(Some(80.0), Some(20.0), None, None)
                    .help("Override")
                    .help_keys([HelpKey::icon(&ALT_ICON, "cmd").size(9.0)]),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    let (tip, _) = open_tip(&mut rt, 30.0, 30.0).expect("resolved tooltip");
    assert_eq!(tip, "Open cmd ⌘ k");

    let caps = keycap_rects(&rt, CAP_FILL);
    assert_eq!(caps.len(), 3);
    // "cmd" matched before upper: true, and "⌘" matched via modifier_icon, both at keycap_icon_size(12.0).
    let g0 = glyphs_inside(&rt, caps[0]);
    let g1 = glyphs_inside(&rt, caps[1]);
    assert_eq!(g0.len(), 1);
    assert_eq!([g0[0][2], g0[0][3]], [12.0, 12.0]);
    assert_eq!(g1.len(), 1);
    assert_eq!([g1[0][2], g1[0][3]], [12.0, 12.0]);

    // Explicit HelpKey::icon + HelpKey::size(9.0) takes precedence over HelpLook::keycap_icon and keycap_icon_size.
    rt.pointer_move(90.0, 30.0);
    rt.frame(1.1);
    rt.frame(2.2);
    let caps_ov = keycap_rects(&rt, CAP_FILL);
    assert_eq!(caps_ov.len(), 1);
    let gov = glyphs_inside(&rt, caps_ov[0]);
    assert_eq!(gov.len(), 1);
    assert_eq!([gov[0][2], gov[0][3]], [9.0, 9.0]);
}

#[test]
fn multi_row_icon_indexing_and_help_replacement() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(
            HelpLook::system(true)
                .keycaps(CAP_FILL, Color::WHITE, TextStyle::new(11.0, 500.0).lh(11.0), false)
                .keycap_shape(16.0, 4.0, 3.0, 2.0, 6.0),
        );
        el().w_full().h_full()
            .child(
                el().key("multi")
                    .size(40.0, 20.0)
                    .pin(Some(20.0), Some(20.0), None, None)
                    .help("Save")
                    .help_keys(["Enter"])
                    .help_row("Send")
                    .help_keys([HelpKey::cmd().size(10.0), HelpKey::text("Enter")]),
            )
            .child(
                el().key("replaced")
                    .size(40.0, 20.0)
                    .pin(Some(80.0), Some(20.0), None, None)
                    .help("Old")
                    .help_keys([HelpKey::cmd().size(10.0)])
                    .help("Fresh")
                    .help_keys(["Enter"]),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    let (tip, _) = open_tip(&mut rt, 30.0, 30.0).expect("multi tooltip");
    assert_eq!(tip, "Save Enter\nSend ⌘ Enter");

    let caps = keycap_rects(&rt, CAP_FILL);
    assert_eq!(caps.len(), 3, "1 cap on row 0 + 2 caps on row 1");
    // Row 0 cap ("Enter") is wider than 16pt; row 1 cap 0 (Command icon) is 16x16 with a 10x10 icon quad.
    assert!(caps[0][2] > 16.0, "row 0 text cap width: {:?}", caps[0]);
    assert_eq!([caps[1][2], caps[1][3]], [16.0, 16.0]);
    let row1_icon = glyphs_inside(&rt, caps[1]);
    assert_eq!(row1_icon.len(), 1);
    assert_eq!([row1_icon[0][2], row1_icon[0][3]], [10.0, 10.0]);

    // Calling .help("Fresh") cleared the old Command icon so "Enter" renders as text, not an icon.
    rt.pointer_move(90.0, 30.0);
    rt.frame(1.1);
    rt.frame(2.2);
    let (tip_rep, _) = rt.help_tooltip().expect("replaced tooltip");
    assert_eq!(tip_rep, "Fresh Enter");
    let caps_rep = keycap_rects(&rt, CAP_FILL);
    assert_eq!(caps_rep.len(), 1);
    assert!(caps_rep[0][2] > 16.0, "replaced keycap renders text, not stale icon: {:?}", caps_rep[0]);
}

#[test]
fn icon_keycap_scales_on_hidpi_fades_out_and_updates_when_icon_changes() {
    fn view(use_alt: &bool, cx: &mut Cx<bool>) -> El {
        cx.help_look(
            HelpLook::system(true)
                .fade(0.2, 0.2, 0.8)
                .keycaps(CAP_FILL, Color::WHITE, TextStyle::new(11.0, 500.0).lh(11.0), false)
                .keycap_shape(16.0, 4.0, 3.0, 2.0, 6.0),
        );
        let key = if *use_alt { HelpKey::icon(&ALT_ICON, "⌘").size(12.0) } else { HelpKey::icon(&BOX_ICON, "⌘").size(10.0) };
        el().w_full().h_full().child(
            el().key("btn")
                .size(40.0, 20.0)
                .pin(Some(20.0), Some(20.0), None, None)
                .help("Act")
                .help_keys([key]),
        )
    }

    // Scale 2.0: 10pt icon renders at 20x20 device pixels once settled.
    let mut rt = Runtime::new(false, view, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.pointer_move(30.0, 30.0);
    rt.frame(0.01);
    rt.frame(1.0); // opens (fading in)
    rt.frame(1.5); // fully settled
    let caps = keycap_rects(&rt, CAP_FILL);
    assert_eq!(caps.len(), 1);
    let g = glyphs_inside(&rt, caps[0]);
    assert_eq!(g.len(), 1);
    assert_eq!([g[0][2], g[0][3]], [20.0, 20.0], "10pt icon at 2x scale is 20px");

    // Switching the icon while keeping the exact same help text updates the drawn icon size.
    rt.state = true;
    rt.invalidate();
    rt.frame(1.6);
    let caps_alt = keycap_rects(&rt, CAP_FILL);
    let g_alt = glyphs_inside(&rt, caps_alt[0]);
    assert_eq!(g_alt.len(), 1);
    assert_eq!([g_alt[0][2], g_alt[0][3]], [24.0, 24.0], "12pt icon at 2x scale is 24px");

    // Moving away triggers fade-out; the leaving tooltip still draws its icon mid-fade.
    rt.pointer_move(250.0, 150.0);
    rt.frame(1.65);
    assert!(rt.help_tooltip().is_none(), "tooltip is closing");
    let leaving_glyphs: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect();
    assert!(!leaving_glyphs.is_empty(), "leaving tooltip keeps drawing its icon during fade-out");
}
