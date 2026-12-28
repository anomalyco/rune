use rune::a11y::{Action, ActionData};
use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col, el, row};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn key_ev(key: Key, shift: bool) -> KeyEvent {
    KeyEvent { key, mods: Mods { shift, ..Mods::default() } }
}

fn el_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

#[test]
fn hsv_and_hsva_conversions_and_hex_round_trips() {
    for r in (0..=255u8).step_by(17) {
        for g in (0..=255u8).step_by(17) {
            for b in (0..=255u8).step_by(17) {
                let hsv = Hsv::from_srgb8([r, g, b]);
                assert_eq!(hsv.to_srgb8(), [r, g, b]);
                let code = format!("#{r:02x}{g:02x}{b:02x}");
                assert_eq!(Hsv::from_hex(&code).map(Hsv::hex).as_deref(), Some(code.as_str()));
                assert_eq!(Hsv::from_color(hsv.to_color()).hex(), code);

                let hsva = Hsva::from_srgba8([r, g, b, 0x80]);
                assert_eq!(hsva.to_srgba8(), [r, g, b, 0x80]);
                let code_a = format!("{code}80");
                assert_eq!(Hsva::from_hex(&code_a).map(Hsva::hex).as_deref(), Some(code_a.as_str()));
                assert_eq!(Hsva::from_color(hsva.to_color()).hex(), code_a);
            }
        }
    }

    // Hsv strictly rejects alpha hex; Hsva accepts #rgb, #rgba, #rrggbb, #rrggbbaa.
    assert_eq!(Hsv::from_hex("#3366ff80"), None);
    assert_eq!(Hsv::from_hex("#f80c"), None);
    assert_eq!(Hsva::from_hex(" #F80 ").map(Hsva::hex).as_deref(), Some("#ff8800ff"));
    assert_eq!(Hsva::from_hex("#f80c").map(Hsva::hex).as_deref(), Some("#ff8800cc"));
    assert_eq!(Hsva::from_hex("3366FF40").map(Hsva::hex).as_deref(), Some("#3366ff40"));
    assert_eq!(Hsva::from_hex("#3366ff40").map(Hsva::hex_rgb).as_deref(), Some("#3366ff"));
    assert_eq!(Hsva::from_hex("#12345"), None);
    assert_eq!(Hsva::default().a, 1.0);

    // NaN & keep_hue
    assert_eq!(Hsv::new(f32::NAN, f32::NAN, 2.0), Hsv { h: 0.0, s: 0.0, v: 1.0 });
    let teal = Hsva::new(180.0, 0.6, 0.7, 0.4);
    let gray = Hsva::from_hex("#80808080").unwrap().keep_hue(teal);
    assert_eq!(gray.h, 180.0);
    assert!((gray.a - 128.0 / 255.0).abs() < 1e-4);
    let black = Hsv::from_hex("#000").unwrap().keep_hue(teal.hsv());
    assert_eq!((black.h, black.s, black.v), (180.0, 0.6, 0.0));
    assert_eq!(Color::from(Hsv::from_hex("#ff0000").unwrap()).a, 1.0);
}

#[test]
fn pack_sv_labels_and_hex_draft_state_machine() {
    for &s in &[0.0f32, 0.25, 0.5, 0.73, 1.0] {
        for &v in &[0.0f32, 0.1, 0.5, 0.89, 1.0] {
            let (us, uv) = unpack_sv(pack_sv(s, v));
            assert!((us - s).abs() <= 1.0 / 4095.0 + 1e-6);
            assert!((uv - v).abs() <= 1.0 / 4095.0 + 1e-6);
        }
    }

    assert_eq!(ColorFormat::Hex.toggle(), ColorFormat::Rgb);
    assert_eq!(ColorFormat::Rgb.toggle(), ColorFormat::Hex);
    assert_eq!(default_label(ColorPickerLabel::Alpha), "Alpha");
    assert_eq!(default_label(ColorPickerLabel::AlphaValue { alpha: 75 }), "75%");

    let custom: ColorLabelsFn = Rc::new(|l| match l {
        ColorPickerLabel::Hue => Some("Teinte".into()),
        ColorPickerLabel::Alpha => Some("   ".into()),
        _ => None,
    });
    assert_eq!(resolve_label(Some(&custom), ColorPickerLabel::Hue), "Teinte");
    assert_eq!(resolve_label(Some(&custom), ColorPickerLabel::Alpha), "Alpha");

    let mut draft = HexDraft::default();
    assert!(step_hex(&mut draft, HexEvent::CommitAsked { force: false }).is_empty());
    assert!(!step_hex(&mut draft, HexEvent::CommitAsked { force: true }).is_empty());
    assert!(step_hex(&mut draft, HexEvent::Edited).is_empty());
    assert_eq!(draft, HexDraft::Editing);
    assert!(!step_hex(&mut draft, HexEvent::CommitAsked { force: false }).is_empty());
    assert!(step_hex(&mut draft, HexEvent::Settled).is_empty());
    assert_eq!(draft, HexDraft::Synced);

    let mut edit = TextEdit::new("#f80");
    sync_hex(&mut edit, Hsv::from_hex("#ff8800").unwrap());
    assert_eq!(edit.text, "#f80", "equivalent shorthand preserved");
    sync_hex(&mut edit, Hsv::from_hex("#00ff00").unwrap());
    assert_eq!(edit.text, "#00ff00");
}

#[test]
fn pure_keyboard_step_math_for_plane_and_alpha() {
    let base = Hsv::new(200.0, 0.5, 0.5);
    assert!((step_plane_key(&key_ev(Key::Right, false), base).unwrap().s - 0.51).abs() < 1e-6);
    assert!((step_plane_key(&key_ev(Key::Left, true), base).unwrap().s - 0.4).abs() < 1e-6);
    assert!((step_plane_key(&key_ev(Key::Up, false), base).unwrap().v - 0.51).abs() < 1e-6);
    assert!((step_plane_key(&key_ev(Key::PageDown, false), base).unwrap().v - 0.4).abs() < 1e-6);
    assert_eq!(
        step_plane_key(&KeyEvent { key: Key::Right, mods: Mods { ctrl: true, ..Mods::default() } }, base),
        None
    );

    assert!((step_alpha_key(&key_ev(Key::Right, false), 0.5).unwrap() - 0.51).abs() < 1e-6);
    assert!((step_alpha_key(&key_ev(Key::Down, true), 0.5).unwrap() - 0.4).abs() < 1e-6);
    assert_eq!(step_alpha_key(&key_ev(Key::Home, false), 0.5), Some(0.0));
    assert_eq!(step_alpha_key(&key_ev(Key::End, false), 0.5), Some(1.0));
}

#[test]
fn runtime_headless_color_picker_plane_hue_alpha_swatches_and_cancel() {
    struct App {
        hsv: Hsv,
        alpha: f32,
        disabled: bool,
        commits: Vec<Hsv>,
        cancels: Vec<Hsv>,
        alpha_commits: Vec<f32>,
        alpha_cancels: Vec<f32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let picker = ColorPicker::with_alpha(s.hsv.with_alpha(s.alpha))
            .disabled(s.disabled)
            .on_change(|s: &mut App, hsv, _| s.hsv = hsv)
            .on_commit(|s: &mut App, hsv, _| s.commits.push(hsv))
            .on_cancel(|s: &mut App, hsv, _| s.cancels.push(hsv))
            .on_alpha_change(|s: &mut App, a, _| s.alpha = a)
            .on_alpha_commit(|s: &mut App, a, _| s.alpha_commits.push(a))
            .on_alpha_cancel(|s: &mut App, a, _| s.alpha_cancels.push(a));

        let swatches = [Hsv::from_hex("#ff0000").unwrap(), Hsv::from_hex("#808080").unwrap()];
        let mut sw_row = picker.wire_swatch_group(row().key("swatches").size(200.0, 24.0).gap(4.0));
        for (i, sw) in swatches.into_iter().enumerate() {
            sw_row = sw_row.child(picker.wire_swatch(el().key(format!("sw{i}")).size(20.0, 20.0), sw, i, 2));
        }

        picker.wire_group(
            col()
                .key("picker")
                .size(200.0, 200.0)
                .gap(8.0)
                .child(picker.wire_plane(el().key("plane").size(200.0, 100.0)))
                .child(picker.wire_hue(el().key("hue").size(200.0, 16.0)))
                .child(picker.wire_alpha(el().key("alpha").size(200.0, 16.0)))
                .child(sw_row),
            Some("Accent"),
        )
    }

    let start = Hsv::from_hex("#3366ff").unwrap();
    let mut rt = Runtime::new(
        App {
            hsv: start,
            alpha: 0.5,
            disabled: false,
            commits: Vec::new(),
            cancels: Vec::new(),
            alpha_commits: Vec::new(),
            alpha_cancels: Vec::new(),
        },
        view,
        (240.0, 240.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "picker").unwrap()["role"], "group");
    assert_eq!(find_a11y(&tree, "plane").unwrap()["role"], "slider");
    assert_eq!(find_a11y(&tree, "hue").unwrap()["role"], "slider");
    let alpha_node = find_a11y(&tree, "alpha").unwrap();
    assert_eq!(alpha_node["role"], "slider");
    assert_eq!(alpha_node["name"], "Alpha");
    assert_eq!(alpha_node["value"], "50%");
    assert_eq!(find_a11y(&tree, "swatches").unwrap()["role"], "radio-group");
    assert_eq!(find_a11y(&tree, "sw0").unwrap()["role"], "radio-button");

    // Plane drag + Escape cancel restores start colour and fires on_cancel only.
    let pr = el_rect(&rt, "plane");
    rt.pointer_down(pr[0] + pr[2] * 0.2, pr[1] + pr[3] * 0.6);
    rt.pointer_move(pr[0] + pr[2] * 0.3, pr[1] + pr[3] * 0.7);
    rt.key(key_ev(Key::Escape, false));
    rt.frame(0.0);
    assert_eq!(rt.state.hsv.hex(), "#3366ff");
    assert_eq!(rt.state.cancels.len(), 1);
    assert!(rt.state.commits.is_empty());

    // Hue drag commit -> 180 deg.
    let hr = el_rect(&rt, "hue");
    let hy = hr[1] + hr[3] * 0.5;
    rt.pointer_down(hr[0] + hr[2] * 0.1, hy);
    rt.pointer_move(hr[0] + hr[2] * 0.5, hy);
    rt.pointer_up(hr[0] + hr[2] * 0.5, hy);
    rt.frame(0.0);
    assert!((rt.state.hsv.h - 180.0).abs() < 1.0);
    assert_eq!(rt.state.commits.len(), 1);

    // Alpha drag + Escape cancel restores 0.5.
    let ar = el_rect(&rt, "alpha");
    let ay = ar[1] + ar[3] * 0.5;
    rt.pointer_down(ar[0] + ar[2] * 0.2, ay);
    rt.pointer_move(ar[0] + ar[2] * 0.9, ay);
    rt.key(key_ev(Key::Escape, false));
    rt.frame(0.0);
    assert!((rt.state.alpha - 0.5).abs() < 1e-4);
    assert_eq!(rt.state.alpha_cancels.len(), 1);
    assert!(rt.state.alpha_commits.is_empty());

    // Alpha keyboard (Right +1%, Shift+Right +10%, End 100%) and SetValue (25%).
    assert!(rt.accessibility_action("alpha", Action::Focus, None));
    rt.key(key_ev(Key::Right, false));
    rt.frame(0.0);
    assert!((rt.state.alpha - 0.51).abs() < 1e-4);
    rt.key(key_ev(Key::Right, true));
    rt.frame(0.0);
    assert!((rt.state.alpha - 0.61).abs() < 1e-4);
    rt.key(key_ev(Key::End, false));
    rt.frame(0.0);
    assert_eq!(rt.state.alpha, 1.0);
    assert!(rt.accessibility_action("alpha", Action::SetValue, Some(ActionData::NumericValue(25.0))));
    rt.frame(0.0);
    assert!((rt.state.alpha - 0.25).abs() < 1e-4);

    // Gray swatch preserves current hue (180 deg).
    let (sx, sy) = rt.find("sw1").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    assert_eq!(rt.state.hsv.hex(), "#808080");
    assert!((rt.state.hsv.h - 180.0).abs() < 1.0);

    // Disabled drops all handlers.
    let commits_before = rt.state.commits.len();
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "plane").unwrap(), "disabled"));
    assert!(has_state(find_a11y(&tree, "alpha").unwrap(), "disabled"));
    let (sx0, sy0) = rt.find("sw0").unwrap();
    rt.pointer_down(sx0, sy0);
    rt.pointer_up(sx0, sy0);
    rt.frame(0.0);
    assert_eq!(rt.state.commits.len(), commits_before);
}

#[test]
fn color_picker_track_inset_custom_steps_and_on_hold() {
    // Pure step helpers with custom fine/Shift steps and non-finite/non-positive fallbacks.
    let base = Hsv::new(100.0, 0.5, 0.5);
    let next = step_plane_key_with(&key_ev(Key::Right, true), base, 0.01, 0.05).unwrap();
    assert!((next.s - 0.55).abs() < 1e-6);
    assert!((next.v - 0.5).abs() < 1e-6);
    let fine_sv = step_plane_key_with(&key_ev(Key::Up, false), Hsv::new(100.0, 0.505, 0.5), 0.005, 0.05).unwrap();
    assert!((fine_sv.s - 0.505).abs() < 1e-6, "untouched axis keeps sub-percent precision");
    assert!((fine_sv.v - 0.505).abs() < 1e-6);
    let fallback_sv = step_plane_key_with(&key_ev(Key::Left, true), base, f32::NAN, -1.0).unwrap();
    assert!((fallback_sv.s - 0.4).abs() < 1e-6);

    assert_eq!(step_hue_key_with(&key_ev(Key::Right, true), base, 1.0, 15.0).unwrap().h, 115.0);
    assert_eq!(step_hue_key_with(&key_ev(Key::Left, false), base, 2.0, 15.0).unwrap().h, 98.0);
    assert!((step_hue_key_with(&key_ev(Key::Right, false), base, 0.5, 15.0).unwrap().h - 100.5).abs() < 1e-6);
    assert_eq!(step_hue_key_with(&key_ev(Key::Home, false), base, 1.0, 15.0).unwrap().h, 0.0);
    assert_eq!(step_hue_key_with(&key_ev(Key::End, false), base, 1.0, 15.0).unwrap().h, 360.0);
    assert!((step_alpha_key_with(&key_ev(Key::Right, true), 0.5, 0.02, 0.05).unwrap() - 0.55).abs() < 1e-6);
    assert!((step_alpha_key_with(&key_ev(Key::Left, false), 0.5, 0.02, 0.05).unwrap() - 0.48).abs() < 1e-6);

    struct App {
        hsv: Hsv,
        alpha: f32,
        inset: f32,
        disabled: bool,
        holds: Vec<bool>,
        log: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let picker = ColorPicker::with_alpha(s.hsv.with_alpha(s.alpha))
            .disabled(s.disabled)
            .track_inset(s.inset)
            .plane_steps(0.01, 0.05)
            .hue_steps(2.0, 15.0)
            .alpha_steps(0.02, 0.05)
            .on_hold(|s: &mut App, held, _| {
                s.holds.push(held);
                s.log.push(if held { "hold:true" } else { "hold:false" });
            })
            .on_change(|s: &mut App, hsv, _| {
                s.hsv = hsv;
                s.log.push("hsv");
            })
            .on_commit(|s: &mut App, _, _| s.log.push("commit"))
            .on_cancel(|s: &mut App, _, _| s.log.push("cancel"))
            .on_alpha_change(|s: &mut App, a, _| s.alpha = a);

        picker.wire_group(
            col()
                .key("picker")
                .size(200.0, 160.0)
                .gap(8.0)
                .child(picker.wire_plane(el().key("plane").size(200.0, 100.0)))
                .child(picker.wire_hue(el().key("hue").size(200.0, 16.0)))
                .child(picker.wire_alpha(el().key("alpha").size(200.0, 16.0))),
            None,
        )
    }

    let mut rt = Runtime::new(
        App {
            hsv: Hsv::new(100.0, 0.5, 0.5),
            alpha: 0.5,
            inset: 10.0,
            disabled: false,
            holds: Vec::new(),
            log: Vec::new(),
        },
        view,
        (240.0, 200.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.frame(0.0);

    // Track width 200, inset 10 => usable span [10, 190] (length 180).
    let hr = el_rect(&rt, "hue");
    let hy = hr[1] + hr[3] * 0.5;
    rt.pointer_down(hr[0] + 10.0, hy);
    rt.frame(0.0);
    assert!((rt.state.hsv.h - 0.0).abs() < 1e-4, "left inset edge maps to 0 deg");
    rt.pointer_move(hr[0] + 55.0, hy); // (55 - 10) / 180 = 0.25 => 90 deg
    rt.frame(0.0);
    assert!((rt.state.hsv.h - 90.0).abs() < 1e-4, "quarter of inset span maps to 90 deg");
    rt.pointer_move(hr[0] + 190.0, hy);
    rt.pointer_up(hr[0] + 190.0, hy);
    rt.frame(0.0);
    assert!((rt.state.hsv.h - 360.0).abs() < 1e-4, "right inset edge maps to 360 deg");
    assert_eq!(rt.state.holds, vec![true, false]);
    assert_eq!(rt.state.log.first(), Some(&"hold:true"));
    assert!(rt.state.log.ends_with(&["commit", "hold:false"]), "log = {:?}", rt.state.log);

    // Alpha inset clamps inside [0, 1] and Escape cancel releases hold (false).
    rt.state.holds.clear();
    let ar = el_rect(&rt, "alpha");
    let ay = ar[1] + ar[3] * 0.5;
    rt.pointer_down(ar[0] + 4.0, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.alpha, 0.0);
    rt.pointer_move(ar[0] + 196.0, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.alpha, 1.0);
    rt.key(key_ev(Key::Escape, false));
    rt.frame(0.0);
    assert!((rt.state.alpha - 0.5).abs() < 1e-4);
    assert_eq!(rt.state.holds, vec![true, false]);

    // Plane drag cancelled via cancel_pointer also releases hold after on_cancel.
    rt.state.holds.clear();
    rt.state.log.clear();
    let pr = el_rect(&rt, "plane");
    rt.pointer_down(pr[0] + 40.0, pr[1] + 40.0);
    rt.frame(0.0);
    rt.cancel_pointer();
    rt.frame(0.0);
    assert_eq!(rt.state.holds, vec![true, false]);
    assert_eq!(rt.state.log.first(), Some(&"hold:true"));
    assert!(rt.state.log.ends_with(&["cancel", "hold:false"]), "log = {:?}", rt.state.log);

    // Oversized inset (>= w / 2) safely produces 0.0 without NaN or inversion.
    rt.update(|s, _| s.inset = 120.0);
    rt.frame(0.0);
    rt.pointer_down(ar[0] + 100.0, ay);
    rt.pointer_up(ar[0] + 100.0, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.alpha, 0.0);

    // Configured keyboard steps on plane, hue, and alpha.
    rt.update(|s, _| {
        s.hsv = Hsv::new(100.0, 0.5, 0.5);
        s.alpha = 0.5;
        s.holds.clear();
    });
    rt.frame(0.0);

    assert!(rt.accessibility_action("plane", Action::Focus, None));
    rt.key(key_ev(Key::Right, true));
    rt.key(key_ev(Key::PageDown, false));
    rt.frame(0.0);
    assert!((rt.state.hsv.s - 0.55).abs() < 1e-4);
    assert!((rt.state.hsv.v - 0.45).abs() < 1e-4);

    assert!(rt.accessibility_action("hue", Action::Focus, None));
    rt.key(key_ev(Key::Right, false));
    rt.frame(0.0);
    assert!((rt.state.hsv.h - 102.0).abs() < 1e-4);
    rt.key(key_ev(Key::Right, true));
    rt.frame(0.0);
    assert!((rt.state.hsv.h - 117.0).abs() < 1e-4);
    rt.key(key_ev(Key::PageDown, false));
    rt.frame(0.0);
    assert!((rt.state.hsv.h - 102.0).abs() < 1e-4);

    assert!(rt.accessibility_action("alpha", Action::Focus, None));
    rt.key(key_ev(Key::Right, false));
    rt.key(key_ev(Key::Right, true));
    rt.frame(0.0);
    assert!((rt.state.alpha - 0.57).abs() < 1e-4);
    assert!(rt.state.holds.is_empty(), "keyboard steps do not trigger on_hold");

    // Disabled picker does not fire on_hold.
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    rt.pointer_down(hr[0] + 50.0, hy);
    rt.pointer_up(hr[0] + 50.0, hy);
    rt.frame(0.0);
    assert!(rt.state.holds.is_empty());
}