use rune::a11y::{Action, ActionData};
use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col, row, text};

use super::*;

#[test]
fn hex_codes_round_trip_exactly() {
    for r in (0..=255u8).step_by(3) {
        for g in (0..=255u8).step_by(3) {
            for b in (0..=255u8).step_by(3) {
                let hsv = Hsv::from_srgb8([r, g, b]);
                assert_eq!(hsv.to_srgb8(), [r, g, b]);
                let code = format!("#{r:02x}{g:02x}{b:02x}");
                assert_eq!(Hsv::from_hex(&code).map(Hsv::hex).as_deref(), Some(code.as_str()));
                assert_eq!(Hsv::from_color(hsv.to_color()).hex(), code, "through Color");
                assert_eq!(Hsv::from_color(rune::color::hex(&code).unwrap()).hex(), code, "from rune's parser");
            }
        }
    }
}

#[test]
fn parses_short_and_long_codes_only() {
    assert_eq!(Hsv::from_hex(" #F80 ").map(Hsv::hex).as_deref(), Some("#ff8800"));
    assert_eq!(Hsv::from_hex("3366FF").map(Hsv::hex).as_deref(), Some("#3366ff"));
    for bad in ["", "#", "#12", "#1234", "#3366ff80", "#33 6ff", "#gg0000", "#ü12"] {
        assert_eq!(Hsv::from_hex(bad), None, "{bad:?}");
    }
    let red = Hsv::from_hex("#ff0000").unwrap();
    assert_eq!((red.h, red.s, red.v), (0.0, 1.0, 1.0));
    let blue = Hsv::from_hex("#0000ff").unwrap();
    assert!((blue.h - 240.0).abs() < 1e-4);
}

#[test]
fn grays_and_black_keep_the_hue_they_had() {
    let teal = Hsv::new(180.0, 0.6, 0.7);
    let gray = Hsv::from_hex("#808080").unwrap().keep_hue(teal);
    assert_eq!(gray.h, 180.0);
    assert_eq!(gray.s, 0.0);
    let black = Hsv::from_hex("#000").unwrap().keep_hue(teal);
    assert_eq!((black.h, black.s, black.v), (180.0, 0.6, 0.0));
    assert_eq!(black.hex(), "#000000");
    let red = Hsv::from_hex("#ff0000").unwrap().keep_hue(teal);
    assert_eq!(red.h, 0.0);
}

struct App {
    color: Hsv,
    hex: TextEdit,
    inputs: ColorInputState,
    use_inputs: bool,
    picking: bool,
    disabled: bool,
    changes: Vec<Hsv>,
    commits: Vec<Hsv>,
    cancels: Vec<Hsv>,
    wire_change: bool,
    french: bool,
    blank_labels: bool,
    footers: Vec<&'static str>,
}

fn app(code: &str) -> App {
    let color = Hsv::from_hex(code).unwrap();
    App {
        color,
        hex: TextEdit::new(code),
        inputs: ColorInputState::new(color),
        use_inputs: false,
        picking: false,
        disabled: false,
        changes: Vec::new(),
        commits: Vec::new(),
        cancels: Vec::new(),
        wire_change: true,
        french: false,
        blank_labels: false,
        footers: Vec::new(),
    }
}

fn view(s: &App, _cx: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let swatches = ["#ff0000", "#00ff00"].map(|c| Hsv::from_hex(c).unwrap());
    let mut picker = ColorPicker::new(s.color)
        .label("Accent")
        .size(240.0, 100.0)
        .disabled(s.disabled)
        .swatches(swatches)
        .on_commit(|s: &mut App, hsv, _| {
            s.color = hsv;
            s.commits.push(hsv);
        })
        .on_cancel(|s: &mut App, hsv, _| {
            s.color = hsv;
            s.cancels.push(hsv);
        })
        .eyedropper(s.picking, |s: &mut App, _| s.picking = !s.picking);
    if s.wire_change {
        picker = picker.on_change(|s: &mut App, hsv, _| {
            s.color = hsv;
            s.changes.push(hsv);
        });
    }
    if s.use_inputs {
        picker = picker.inputs(&s.inputs, |s: &mut App| &mut s.inputs);
    } else {
        picker = picker.hex_field(&s.hex, |s: &mut App| &mut s.hex);
    }
    if s.french {
        picker = picker.labels(|lbl| match lbl {
            ColorPickerLabel::Square => Some("Saturation et luminosité".into()),
            ColorPickerLabel::SquareValue { saturation, brightness } => {
                Some(format!("Sat {saturation} %, lum {brightness} %"))
            }
            ColorPickerLabel::Hue => Some("Teinte".into()),
            ColorPickerLabel::HueValue { degrees } => Some(format!("{degrees} deg")),
            ColorPickerLabel::Hex => Some("Code hex".into()),
            ColorPickerLabel::HexPlaceholder => Some("#rrvvbb".into()),
            ColorPickerLabel::Format(ColorFormat::Hex) => Some("HEX".into()),
            ColorPickerLabel::Format(ColorFormat::Rgb) => Some("RVB".into()),
            ColorPickerLabel::SwitchFormat(ColorFormat::Hex) => Some("Passer en HEX".into()),
            ColorPickerLabel::SwitchFormat(ColorFormat::Rgb) => Some("Passer en RVB".into()),
            ColorPickerLabel::Red => Some("Rouge".into()),
            ColorPickerLabel::Green => Some("Vert".into()),
            ColorPickerLabel::Blue => Some("Bleu".into()),
            ColorPickerLabel::RedShort => Some("R".into()),
            ColorPickerLabel::GreenShort => Some("V".into()),
            ColorPickerLabel::BlueShort => Some("B".into()),
            ColorPickerLabel::Eyedropper => Some("Pipette".into()),
            ColorPickerLabel::EyedropperHelp => Some("Prélever une couleur".into()),
            ColorPickerLabel::Swatches => Some("Couleurs suggérées".into()),
            _ => None,
        });
    } else if s.blank_labels {
        picker = picker.labels(|lbl| match lbl {
            ColorPickerLabel::Hue => Some("   ".into()),
            ColorPickerLabel::Square => Some(String::new()),
            ColorPickerLabel::Swatches => Some("Palette".into()),
            _ => None,
        });
    }
    for (i, label) in s.footers.iter().enumerate() {
        picker = picker.footer(row().key(format!("footer-row-{i}")).child(text(*label)));
    }
    col().padding(20.0).child(picker.build(&k))
}

fn mount(s: App) -> Runtime<App> {
    let mut rt = Runtime::new(s, view, (320.0, 380.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt
}

fn rect_of(rt: &Runtime<App>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn text_of(rt: &Runtime<App>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("missing text element keyed {key:?}"))
}

fn click(rt: &mut Runtime<App>, key: &str, fx: f32, fy: f32) {
    let r = rect_of(rt, key);
    let (x, y) = (r[0] + r[2] * fx, r[1] + r[3] * fy);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn blur(rt: &mut Runtime<App>) {
    rt.pointer_down(2.0, 2.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(2.0, 2.0);
    rt.frame(1.0 / 60.0);
}

fn press(rt: &mut Runtime<App>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn the_square_picks_saturation_and_brightness_and_the_field_follows() {
    let mut rt = mount(app("#ff0000"));
    click(&mut rt, "square", 0.5, 0.25);
    let c = rt.state.color;
    assert!((c.s - 0.5).abs() < 0.02 && (c.v - 0.75).abs() < 0.02, "{c:?}");
    assert_eq!(c.h, 0.0, "the square keeps the hue");
    assert_eq!(rt.state.hex.text, c.hex());
    assert_eq!(rt.state.commits.len(), 1);
    assert_eq!(rt.state.commits[0], c);

    // The square has focus now: Right adds saturation, Down takes away brightness.
    let before = rt.state.color;
    press(&mut rt, Key::Right);
    press(&mut rt, Key::Down);
    let after = rt.state.color;
    assert!((after.s - snap(before.s + STEP)).abs() < 1e-5, "{before:?} -> {after:?}");
    assert!((after.v - snap(snap(before.v) - STEP)).abs() < 1e-5, "{before:?} -> {after:?}");
    assert_eq!(rt.state.hex.text, after.hex());
    assert_eq!(rt.state.commits.len(), 3, "each keyboard step commits once");
    assert_eq!(*rt.state.commits.last().unwrap(), after);
}

#[test]
fn dragging_to_black_and_back_keeps_the_hue() {
    let mut rt = mount(app("#3366ff"));
    let hue = rt.state.color.h;
    click(&mut rt, "square", 0.5, 0.5);
    for _ in 0..6 {
        press(&mut rt, Key::PageDown);
    }
    assert_eq!(rt.state.color.v, 0.0);
    assert_eq!(rt.state.hex.text, "#000000");
    assert_eq!(rt.state.color.h, hue);
    press(&mut rt, Key::PageUp);
    assert_eq!(rt.state.color.h, hue);
    assert!((rt.state.color.v - 0.1).abs() < 1e-5);
}

#[test]
fn the_hue_strip_sets_hue() {
    let mut rt = mount(app("#ff0000"));
    click(&mut rt, "hue", 0.5, 0.5);
    assert!((rt.state.color.h - 180.0).abs() < 3.0, "{:?}", rt.state.color);
    assert_eq!(rt.state.color.s, 1.0);
    assert_eq!(rt.state.hex.text, rt.state.color.hex());
    assert_eq!(rt.state.commits.len(), 1);
}

#[test]
fn a_whole_typed_code_changes_the_color() {
    let mut rt = mount(app("#ff0000"));
    click(&mut rt, "input", 0.5, 0.5);
    // Typing the last character runs the field's change handler without committing yet.
    rt.update(|s, _| s.hex.replace_text("#00"));
    rt.frame(1.0 / 60.0);
    press(&mut rt, Key::Text("f".into()));
    assert_eq!(rt.state.color.hex(), "#0000ff");
    assert_eq!(rt.state.hex.text, "#00f", "the field keeps what was typed");
    assert!(rt.state.commits.is_empty(), "typing alone does not commit");
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.hex.text, "#0000ff", "Return writes the full code");
    assert_eq!(rt.state.commits.len(), 1, "Return commits once");
    assert_eq!(rt.state.commits[0].hex(), "#0000ff");
}

#[test]
fn swatches_choose_and_the_eyedropper_toggles() {
    let mut rt = mount(app("#3366ff"));
    click(&mut rt, "swatch1", 0.5, 0.5);
    assert_eq!(rt.state.color.hex(), "#00ff00");
    assert_eq!(rt.state.hex.text, "#00ff00");
    assert_eq!(rt.state.commits.len(), 1);
    assert_eq!(rt.state.commits[0].hex(), "#00ff00");
    assert!(rt.state.cancels.is_empty());
    click(&mut rt, "eyedropper", 0.5, 0.5);
    assert!(rt.state.picking);
}

#[test]
fn sync_hex_leaves_an_equivalent_code_alone() {
    let mut edit = TextEdit::new("#abc");
    ColorPicker::sync_hex(&mut edit, Hsv::from_hex("#aabbcc").unwrap());
    assert_eq!(edit.text, "#abc");
    ColorPicker::sync_hex(&mut edit, Hsv::from_hex("#123456").unwrap());
    assert_eq!(edit.text, "#123456");
}

#[test]
fn drag_scratch_holds_saturation_and_value() {
    let (s, v) = unpack(pack(0.37, 0.81));
    assert!((s - 0.37).abs() < 1.0 / 4095.0 && (v - 0.81).abs() < 1.0 / 4095.0);
    assert_eq!(unpack(pack(1.0, 0.0)), (1.0, 0.0));
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn states(node: &rune::rune_json::Value) -> Vec<&str> {
    node["states"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default()
}

#[test]
fn square_and_hue_drags_stream_on_change_and_commit_once_on_release() {
    let mut rt = mount(app("#3366ff"));
    let r = rect_of(&rt, "square");
    rt.pointer_down(r[0] + r[2] * 0.2, r[1] + r[3] * 0.2);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(r[0] + r[2] * 0.4, r[1] + r[3] * 0.3);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(r[0] + r[2] * 0.8, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.changes.len() >= 3, "live updates streamed during drag");
    assert!(rt.state.commits.is_empty(), "no commit before pointer release");
    rt.pointer_up(r[0] + r[2] * 0.8, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.commits.len(), 1, "exactly one commit on release");
    assert_eq!(rt.state.commits[0], *rt.state.changes.last().unwrap());
    assert!(rt.state.cancels.is_empty());

    rt.state.changes.clear();
    rt.state.commits.clear();
    let hr = rect_of(&rt, "hue");
    let hy = hr[1] + hr[3] * 0.5;
    rt.pointer_down(hr[0] + hr[2] * 0.1, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(hr[0] + hr[2] * 0.5, hy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.changes.len() >= 2);
    assert!(rt.state.commits.is_empty());
    rt.pointer_up(hr[0] + hr[2] * 0.5, hy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.commits.len(), 1);
    assert_eq!(rt.state.commits[0], *rt.state.changes.last().unwrap());
    assert!(rt.state.cancels.is_empty());
}

#[test]
fn escape_puts_back_the_color_a_square_drag_started_from() {
    let mut rt = mount(app("#3366ff"));
    let start = rt.state.color;
    let r = rect_of(&rt, "square");
    rt.pointer_down(r[0] + r[2] * 0.2, r[1] + r[3] * 0.6);
    rt.pointer_move(r[0] + r[2] * 0.3, r[1] + r[3] * 0.7);
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.state.color.hex(), "#3366ff", "the drag moved the color");
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.color.hex(), "#3366ff", "Escape restores the starting color");
    assert!((rt.state.color.s - start.s).abs() <= 1.0 / 4095.0);
    assert!((rt.state.color.v - start.v).abs() <= 1.0 / 4095.0);
    assert_eq!(rt.state.color.h, start.h);
    assert_eq!(rt.state.hex.text, "#3366ff", "the field follows the restore");
    assert_eq!(rt.state.cancels.len(), 1, "on_cancel fired once");
    assert_eq!(rt.state.cancels[0].hex(), "#3366ff");
    assert!(rt.state.commits.is_empty(), "on_commit must not fire on cancel");
    rt.pointer_up(r[0] + r[2] * 0.3, r[1] + r[3] * 0.7);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.color.hex(), "#3366ff", "release after Escape keeps it");
    assert!(rt.state.commits.is_empty());
    assert_eq!(rt.state.cancels.len(), 1);
}

#[test]
fn escape_puts_back_the_hue_a_strip_drag_started_from() {
    let mut rt = mount(app("#3366ff"));
    let start = rt.state.color;
    let r = rect_of(&rt, "hue");
    let y = r[1] + r[3] * 0.5;
    rt.pointer_down(r[0] + r[2] * 0.1, y);
    rt.pointer_move(r[0] + r[2] * 0.2, y);
    rt.frame(1.0 / 60.0);
    assert!((rt.state.color.h - 72.0).abs() < 3.0, "{:?}", rt.state.color);
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.color, start, "the hue comes back exactly");
    assert_eq!(rt.state.hex.text, "#3366ff");
    assert_eq!(rt.state.cancels, vec![start]);
    assert!(rt.state.commits.is_empty());
}

#[test]
fn lost_pointer_cancels_square_and_hue_drag_without_commit() {
    let mut rt = mount(app("#3366ff"));
    let start = rt.state.color;
    let r = rect_of(&rt, "square");
    rt.pointer_down(r[0] + r[2] * 0.2, r[1] + r[3] * 0.6);
    rt.pointer_move(r[0] + r[2] * 0.3, r[1] + r[3] * 0.7);
    rt.frame(1.0 / 60.0);
    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.color.hex(), "#3366ff");
    assert_eq!(rt.state.cancels.len(), 1);
    assert!(rt.state.commits.is_empty());

    let hr = rect_of(&rt, "hue");
    let hy = hr[1] + hr[3] * 0.5;
    rt.pointer_down(hr[0] + hr[2] * 0.1, hy);
    rt.frame(1.0 / 60.0);
    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.color.h, start.h);
    assert_eq!(rt.state.cancels.len(), 2);
    assert!(rt.state.commits.is_empty());
}

#[test]
fn assistive_slider_actions_commit() {
    let mut rt = mount(app("#3366ff"));
    assert!(rt.accessibility_action("square", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert!(rt.accessibility_action("square", Action::SetValue, Some(ActionData::NumericValue(50.0))));
    rt.frame(1.0 / 60.0);
    assert!(rt.accessibility_action("hue", Action::Decrement, None));
    rt.frame(1.0 / 60.0);
    assert!(rt.accessibility_action("hue", Action::SetValue, Some(ActionData::NumericValue(90.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.commits.len(), 4);
    assert_eq!(rt.state.color.h, 90.0);
    assert!((rt.state.color.s - 0.5).abs() < 1e-4);
}

#[test]
fn commit_and_cancel_work_without_on_change() {
    let mut rt = mount(App { wire_change: false, ..app("#3366ff") });
    let r = rect_of(&rt, "square");
    rt.pointer_down(r[0] + r[2] * 0.2, r[1] + r[3] * 0.2);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.color.hex(), "#3366ff", "no on_change registered");
    assert!(rt.state.commits.is_empty());
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.cancels.len(), 1);
    assert!(rt.state.commits.is_empty());

    click(&mut rt, "swatch0", 0.5, 0.5);
    assert_eq!(rt.state.color.hex(), "#ff0000");
    assert_eq!(rt.state.commits.len(), 1);
}

#[test]
fn standalone_hex_field_invalid_reverts_without_commit_and_blur_commits_short_code() {
    let mut rt = mount(app("#ff0000"));
    click(&mut rt, "input", 0.5, 0.5);
    rt.update(|s, _| s.hex.replace_text("nope"));
    rt.frame(1.0 / 60.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.hex.text, "#ff0000");
    assert!(rt.state.commits.is_empty());

    // Blurring an untouched canonical code does not emit a spurious commit.
    blur(&mut rt);
    assert!(rt.state.commits.is_empty());

    // Typing a shorthand code and blurring tidies and commits it once.
    click(&mut rt, "input", 0.5, 0.5);
    rt.update(|s, _| s.hex.replace_text("#0f"));
    rt.frame(1.0 / 60.0);
    press(&mut rt, Key::Text("0".into()));
    assert_eq!(rt.state.color.hex(), "#00ff00");
    assert!(rt.state.commits.is_empty());
    blur(&mut rt);
    assert_eq!(rt.state.hex.text, "#00ff00");
    assert_eq!(rt.state.commits.len(), 1);
    assert_eq!(rt.state.commits[0].hex(), "#00ff00");
}

#[test]
fn color_input_state_and_sync_helpers() {
    assert_eq!(ColorFormat::default(), ColorFormat::Hex);
    assert_eq!(ColorFormat::Hex.toggle(), ColorFormat::Rgb);
    assert_eq!(ColorFormat::Rgb.toggle(), ColorFormat::Hex);

    let c1 = Hsv::from_hex("#3366ff").unwrap();
    let mut st = ColorInputState::new(c1).with_format(ColorFormat::Rgb);
    assert_eq!(st.format(), ColorFormat::Rgb);
    assert_eq!(st.hex().text, "#3366ff");
    assert_eq!(st.rgb().each_ref().map(|f| f.text()), ["51", "102", "255"]);

    let c2 = Hsv::from_hex("#123456").unwrap();
    ColorPicker::sync_inputs(&mut st, c2);
    assert_eq!(st.hex().text, "#123456");
    assert_eq!(st.rgb().each_ref().map(|f| f.text()), ["18", "52", "86"]);

    let mut rgb = [
        NumberFieldState::new(Some(0.0)),
        NumberFieldState::new(Some(0.0)),
        NumberFieldState::new(Some(0.0)),
    ];
    ColorPicker::sync_rgb(&mut rgb, Hsv::from_srgb8([200, 100, 50]));
    assert_eq!(rgb.each_ref().map(|f| f.as_i64()), [Some(200), Some(100), Some(50)]);
    assert_eq!(rgb.each_ref().map(|f| f.text()), ["200", "100", "50"]);
}

#[test]
fn inputs_switcher_toggles_hex_and_rgb_and_commits_cleanly() {
    let mut rt = mount(App { use_inputs: true, ..app("#3366ff") });
    let tree = rt.accessibility_json();
    let toggle = find_a11y(&tree, "format").unwrap();
    assert_eq!(toggle["role"], "button");
    assert_eq!(toggle["name"], "Switch to RGB");
    assert_eq!(text_of(&rt, "format-text"), "Hex");

    // Edit exact 6-digit hex and blur: commits once; focusing and blurring untouched does not.
    click(&mut rt, "input", 0.5, 0.5);
    rt.update(|s, _| s.inputs.hex_mut().replace_text("#00ff0"));
    rt.frame(1.0 / 60.0);
    press(&mut rt, Key::Text("0".into()));
    assert_eq!(rt.state.color.hex(), "#00ff00");
    assert_eq!(rt.state.inputs.rgb().each_ref().map(|f| f.text()), ["0", "255", "0"]);
    assert!(rt.state.commits.is_empty());
    blur(&mut rt);
    assert_eq!(rt.state.commits.len(), 1);
    assert_eq!(rt.state.commits[0].hex(), "#00ff00");

    click(&mut rt, "input", 0.5, 0.5);
    blur(&mut rt);
    assert_eq!(rt.state.commits.len(), 1, "untouched blur does not commit");

    // Enter commits once and a subsequent blur does not double-fire.
    click(&mut rt, "input", 0.5, 0.5);
    rt.update(|s, _| s.inputs.hex_mut().replace_text("#12"));
    rt.frame(1.0 / 60.0);
    press(&mut rt, Key::Text("3".into()));
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.inputs.hex().text, "#112233");
    assert_eq!(rt.state.commits.len(), 2);
    blur(&mut rt);
    assert_eq!(rt.state.commits.len(), 2, "blur after Enter must not double-commit");

    // Switch to RGB mode.
    click(&mut rt, "format", 0.5, 0.5);
    assert_eq!(rt.state.inputs.format(), ColorFormat::Rgb);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "format").unwrap()["name"], "Switch to Hex");
    assert_eq!(text_of(&rt, "format-text"), "RGB");
    assert_eq!(text_of(&rt, "rgb-r-label"), "R");
    assert_eq!(text_of(&rt, "rgb-g-label"), "G");
    assert_eq!(text_of(&rt, "rgb-b-label"), "B");

    let r_node = find_a11y(find_a11y(&tree, "rgb-r-field").unwrap(), "input").unwrap();
    let g_node = find_a11y(find_a11y(&tree, "rgb-g-field").unwrap(), "input").unwrap();
    let b_node = find_a11y(find_a11y(&tree, "rgb-b-field").unwrap(), "input").unwrap();
    assert_eq!((r_node["role"].as_str(), r_node["name"].as_str()), (Some("spin-button"), Some("Red")));
    assert_eq!((g_node["role"].as_str(), g_node["name"].as_str()), (Some("spin-button"), Some("Green")));
    assert_eq!((b_node["role"].as_str(), b_node["name"].as_str()), (Some("spin-button"), Some("Blue")));
    assert_eq!(r_node["range"], rune::rune_json::json!([17.0, 0.0, 255.0, 1.0]));

    // Step red channel up via keyboard -> updates color, syncs hex, commits once.
    rt.state.commits.clear();
    click(&mut rt, "rgb-r-field", 0.5, 0.5);
    press(&mut rt, Key::Up);
    assert_eq!(rt.state.color.to_srgb8(), [18, 34, 51]);
    assert_eq!(rt.state.inputs.hex().text, "#122233");
    assert_eq!(rt.state.commits.len(), 1);

    // Type out-of-range value -> invalid until Enter clamps to 255 and commits.
    rt.state.commits.clear();
    rt.update(|s, _| s.inputs.rgb_mut()[0].edit_mut().replace_text("99"));
    rt.frame(1.0 / 60.0);
    press(&mut rt, Key::Text("9".into()));
    assert!(rt.state.inputs.rgb()[0].is_invalid());
    assert!(rt.state.commits.is_empty());
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.color.to_srgb8(), [255, 34, 51]);
    assert_eq!(rt.state.inputs.rgb()[0].text(), "255");
    assert_eq!(rt.state.inputs.hex().text, "#ff2233");
    assert_eq!(rt.state.commits.len(), 1);

    // Swatch press while in RGB mode syncs both RGB and hex.
    click(&mut rt, "swatch1", 0.5, 0.5);
    assert_eq!(rt.state.inputs.rgb().each_ref().map(|f| f.text()), ["0", "255", "0"]);
    assert_eq!(rt.state.inputs.hex().text, "#00ff00");

    // Toggle back to Hex.
    click(&mut rt, "format", 0.5, 0.5);
    assert_eq!(rt.state.inputs.format(), ColorFormat::Hex);
    assert_eq!(rt.state.inputs.hex().text, "#00ff00");
}

#[test]
fn footer_slot_mounts_custom_rows_only_when_provided() {
    let rt = mount(app("#3366ff"));
    assert!(rt.elements().into_iter().all(|e| e.key.as_deref() != Some("footer")));

    let rt = mount(App { footers: vec!["Alpha", "HSL"], ..app("#3366ff") });
    let footer_rect = rect_of(&rt, "footer");
    let swatches_rect = rect_of(&rt, "swatches");
    assert!(footer_rect[1] >= swatches_rect[1] + swatches_rect[3], "footer renders beneath swatches");
    let r0 = rect_of(&rt, "footer-row-0");
    let r1 = rect_of(&rt, "footer-row-1");
    assert!(r1[1] > r0[1], "multiple footers stack vertically");
}

#[test]
fn labels_override_visible_and_accessible_strings_and_fallback_on_blank() {
    let mut rt = mount(App { use_inputs: true, french: true, ..app("#00ff00") });
    let tree = rt.accessibility_json();
    let square = find_a11y(&tree, "square").unwrap();
    assert_eq!(square["name"], "Saturation et luminosité");
    assert_eq!(square["value"], "Sat 100 %, lum 100 %");
    let hue = find_a11y(&tree, "hue").unwrap();
    assert_eq!(hue["name"], "Teinte");
    assert_eq!(hue["value"], "120 deg");
    let hex_input = find_a11y(find_a11y(&tree, "hex").unwrap(), "input").unwrap();
    assert_eq!(hex_input["name"], "Code hex");
    assert_eq!(hex_input["placeholder"], "#rrvvbb");
    assert_eq!(find_a11y(&tree, "format").unwrap()["name"], "Passer en RVB");
    assert_eq!(text_of(&rt, "format-text"), "HEX");
    let eyedropper = find_a11y(&tree, "eyedropper").unwrap();
    assert_eq!(eyedropper["name"], "Pipette");
    assert_eq!(eyedropper["description"], "Prélever une couleur");
    assert_eq!(find_a11y(&tree, "swatches").unwrap()["name"], "Couleurs suggérées");

    click(&mut rt, "format", 0.5, 0.5);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "format").unwrap()["name"], "Passer en HEX");
    assert_eq!(text_of(&rt, "format-text"), "RVB");
    assert_eq!(find_a11y(find_a11y(&tree, "rgb-r-field").unwrap(), "input").unwrap()["name"], "Rouge");
    assert_eq!(find_a11y(find_a11y(&tree, "rgb-g-field").unwrap(), "input").unwrap()["name"], "Vert");
    assert_eq!(find_a11y(find_a11y(&tree, "rgb-b-field").unwrap(), "input").unwrap()["name"], "Bleu");
    assert_eq!(text_of(&rt, "rgb-g-label"), "V");

    // None and whitespace-only strings fall back to default English.
    let rt_blank = mount(App { blank_labels: true, ..app("#00ff00") });
    let tree = rt_blank.accessibility_json();
    assert_eq!(find_a11y(&tree, "square").unwrap()["name"], "Saturation and brightness");
    assert_eq!(find_a11y(&tree, "hue").unwrap()["name"], "Hue");
    assert_eq!(find_a11y(&tree, "swatches").unwrap()["name"], "Palette");
}

#[test]
fn a_disabled_picker_changes_nothing_and_says_so() {
    let mut rt = mount(App { disabled: true, picking: true, ..app("#3366ff") });
    let tree = rt.accessibility_json();
    for key in ["square", "hue", "swatch0", "eyedropper"] {
        let node = find_a11y(&tree, key).unwrap_or_else(|| panic!("{key} node"));
        assert!(states(node).contains(&"disabled"), "{key} reads as disabled: {node}");
    }
    let eyedropper = find_a11y(&tree, "eyedropper").unwrap();
    assert!(states(eyedropper).contains(&"checked"), "it still says it is on: {eyedropper}");

    for (key, fx, fy) in [("square", 0.5, 0.5), ("hue", 0.5, 0.5), ("swatch0", 0.5, 0.5), ("eyedropper", 0.5, 0.5)] {
        click(&mut rt, key, fx, fy);
    }
    for key in [Key::Right, Key::Up, Key::PageDown] {
        press(&mut rt, key);
    }
    assert!(rt.state.changes.is_empty());
    assert!(rt.state.commits.is_empty());
    assert!(rt.state.cancels.is_empty());
    assert_eq!(rt.state.color.hex(), "#3366ff");
    assert!(rt.state.picking, "the eyedropper didn't toggle");

    let mut rt_rgb = mount(App {
        disabled: true,
        use_inputs: true,
        inputs: ColorInputState::new(Hsv::from_hex("#3366ff").unwrap()).with_format(ColorFormat::Rgb),
        ..app("#3366ff")
    });
    let tree = rt_rgb.accessibility_json();
    assert!(states(find_a11y(&tree, "format").unwrap()).contains(&"disabled"));
    click(&mut rt_rgb, "format", 0.5, 0.5);
    assert_eq!(rt_rgb.state.inputs.format(), ColorFormat::Rgb);
}

#[test]
fn square_and_strip_are_sliders_and_swatches_a_radio_group() {
    let rt = mount(app("#00ff00"));
    let tree = rt.accessibility_json();
    let square = find_a11y(&tree, "square").unwrap();
    assert_eq!(square["role"], "slider");
    assert_eq!(square["name"], "Saturation and brightness");
    assert_eq!(square["value"], "Saturation 100%, brightness 100%");
    assert_eq!(square["range"], rune::rune_json::json!([100.0, 0.0, 100.0, 1.0]));
    let hue = find_a11y(&tree, "hue").unwrap();
    assert_eq!(hue["role"], "slider");
    assert_eq!(hue["name"], "Hue");
    assert_eq!(hue["value"], "120°");
    assert_eq!(hue["range"], rune::rune_json::json!([120.0, 0.0, 360.0, 1.0]));
    let group = find_a11y(&tree, "swatches").unwrap();
    assert_eq!(group["role"], "radio-group");
    assert_eq!(group["name"], "Suggested colors");
    let red = find_a11y(&tree, "swatch0").unwrap();
    let green = find_a11y(&tree, "swatch1").unwrap();
    assert_eq!((red["role"].as_str(), red["name"].as_str()), (Some("radio-button"), Some("#ff0000")));
    assert_eq!(states(red), ["unchecked"]);
    assert_eq!(states(green), ["checked"], "the swatch matching the color is checked");
    let eyedropper = find_a11y(&tree, "eyedropper").unwrap();
    assert_eq!(states(eyedropper), ["unchecked"]);
}
