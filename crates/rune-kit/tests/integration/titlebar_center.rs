//! `WindowTitlebar::center` and `WindowTitlebar::title`: geometric centering independent of
//! asymmetric leading/trailing widths and `ChromeInsets`, dynamic clearance and shrinking without
//! overlap, RTL support, window dragging, and compatibility with `.tabs(..)`.

use rune::{ChromeInsets, Cx, Direction, El, Env, Runtime, TitlebarAction, col, el, row, text};
use rune_kit::{Button, IconButton, Kit, WindowTitlebar};

use crate::support::find;

#[derive(Default)]
struct State {
    insets: ChromeInsets,
    leading_w: f32,
    trailing_w: f32,
    mode: Mode,
    rtl: bool,
    lead_clicks: usize,
    center_clicks: usize,
    trail_clicks: usize,
}

#[derive(Clone)]
enum Mode {
    Title(String),
    CenterBox(f32),
    CenterRow(String),
    CenterButton,
    Tabs,
}

impl Default for Mode {
    fn default() -> Self {
        Self::Title(String::new())
    }
}

fn insets(height: f32, leading: f32, trailing: f32) -> ChromeInsets {
    let mut i = ChromeInsets::default();
    i.height = height;
    i.leading = leading;
    i.trailing = trailing;
    i
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = Kit::neutral(true);
    let mut bar = WindowTitlebar::from_insets(s.insets);
    if s.rtl {
        bar = bar.direction(Direction::Rtl);
    }
    if s.leading_w > 0.0 {
        bar = bar.leading(
            el().key("lead-item")
                .size(s.leading_w, 24.0)
                .role("button")
                .on_press(|s: &mut State| s.lead_clicks += 1),
        );
    }
    if s.trailing_w > 0.0 {
        bar = bar.trailing(
            el().key("trail-item")
                .size(s.trailing_w, 24.0)
                .role("button")
                .on_press(|s: &mut State| s.trail_clicks += 1),
        );
    }
    bar = match &s.mode {
        Mode::Title(t) => bar.title(t.clone()),
        Mode::CenterBox(w) => bar.center(el().key("center-box").size(*w, 24.0)),
        Mode::CenterRow(t) => bar.center(
            // Deliberately no `.shrink()` on the wrapper row: `WindowTitlebar::center` must make
            // the obvious composite title row shrink cleanly rather than overflowing into sides.
            row()
                .key("center-row")
                .gap(6.0)
                .center_y()
                .child(el().key("center-icon").size(16.0, 16.0))
                .child(text(t.clone()).key("center-label").font(k.ty.ui_medium).color(k.c.text_base).truncate()),
        ),
        Mode::CenterButton => bar.center(
            Button::new("Workspace")
                .on_press(|s: &mut State| s.center_clicks += 1)
                .build(&k)
                .key("center-btn"),
        ),
        Mode::Tabs => bar.tabs(el().key("tab-strip").size(120.0, 24.0)),
    };
    let mut root = col().w_full().h_full().child(bar.build(&k));
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

fn mount(state: State, size: (f32, f32)) -> Runtime<State> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn mid_x(r: [f32; 4]) -> f32 {
    r[0] + r[2] * 0.5
}

fn probe_drag(rt: &mut Runtime<State>, x: f32, y: f32) -> Option<TitlebarAction> {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        if rt.take_titlebar_action().is_none() {
            rt.pointer_move(x + 10.0, y);
        }
    }
    let action = rt.take_titlebar_action();
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    action
}

#[test]
fn center_and_title_stay_geometrically_centered_with_asymmetric_sides_and_insets() {
    // macOS-style insets + wide leading menu bar + narrow trailing bell.
    let rt = mount(
        State {
            insets: insets(38.0, 78.0, 0.0),
            leading_w: 180.0,
            trailing_w: 28.0,
            mode: Mode::Title("Document.md".into()),
            ..State::default()
        },
        (1000.0, 200.0),
    );
    let title = find(&rt, "titlebar-title").rect;
    assert!(
        (mid_x(title) - 500.0).abs() <= 0.5,
        "title midpoint {} should sit at window centre 500.0 (rect={title:?})",
        mid_x(title)
    );
    let lead = find(&rt, "lead-item").rect;
    let trail = find(&rt, "trail-item").rect;
    assert!((lead[0] - (78.0 + 14.0)).abs() <= 0.5, "leading clears macOS inset + pad: {lead:?}");
    assert!(((trail[0] + trail[2]) - (1000.0 - 12.0)).abs() <= 0.5, "trailing clears right pad: {trail:?}");

    // Windows-style insets + wide leading menu bar + narrow trailing bell + custom `.center(..)`.
    let rt = mount(
        State {
            insets: insets(32.0, 0.0, 138.0),
            leading_w: 220.0,
            trailing_w: 28.0,
            mode: Mode::CenterBox(120.0),
            ..State::default()
        },
        (1000.0, 200.0),
    );
    let center = find(&rt, "center-box").rect;
    let lead = find(&rt, "lead-item").rect;
    let trail = find(&rt, "trail-item").rect;
    assert!((center[2] - 120.0).abs() <= 0.5, "center keeps intrinsic width: {center:?}");
    assert!(
        (mid_x(center) - 500.0).abs() <= 0.5,
        "center midpoint {} should sit at window centre 500.0 (rect={center:?})",
        mid_x(center)
    );
    assert!((lead[0] - 14.0).abs() <= 0.5, "leading starts at leading_pad: {lead:?}");
    assert!(
        ((trail[0] + trail[2]) - (1000.0 - 138.0 - 12.0)).abs() <= 0.5,
        "trailing clears Windows caption buttons + pad: {trail:?}"
    );
}

#[test]
fn center_clears_wide_sides_and_shrinks_cleanly_without_overlap() {
    let long = "Quarterly_Architecture_Review_Notes_2026_Final_v12_With_Extra_Suffix.md";

    // `.title(..)` under tight width with wide leading menu bar and Windows caption buttons.
    let rt = mount(
        State {
            insets: insets(32.0, 0.0, 138.0),
            leading_w: 220.0,
            trailing_w: 28.0,
            mode: Mode::Title(long.into()),
            ..State::default()
        },
        (560.0, 200.0),
    );
    let lead = find(&rt, "lead-item").rect;
    let title = find(&rt, "titlebar-title").rect;
    let trail = find(&rt, "trail-item").rect;
    assert!((lead[2] - 220.0).abs() <= 0.5, "leading menu keeps width: {lead:?}");
    assert!((trail[2] - 28.0).abs() <= 0.5, "trailing bell keeps width: {trail:?}");
    assert!(
        title[0] >= lead[0] + lead[2] + 5.5,
        "title left {} must clear leading right {} + gap",
        title[0],
        lead[0] + lead[2]
    );
    assert!(
        title[0] + title[2] <= trail[0] - 5.5,
        "title right {} must clear trailing left {} - gap",
        title[0] + title[2],
        trail[0]
    );
    assert!(
        trail[0] + trail[2] <= 560.0 - 138.0 - 11.5,
        "trailing must stay clear of Windows caption buttons: {trail:?}"
    );
    assert!(title[2] > 20.0, "title keeps remaining space instead of collapsing: {title:?}");

    // Composite `.center(row().child(icon).child(text(..).truncate()))` without caller `.shrink()`.
    let rt = mount(
        State {
            insets: insets(38.0, 78.0, 0.0),
            leading_w: 180.0,
            trailing_w: 28.0,
            mode: Mode::CenterRow(long.into()),
            ..State::default()
        },
        (520.0, 200.0),
    );
    let lead = find(&rt, "lead-item").rect;
    let row_r = find(&rt, "center-row").rect;
    let label_r = find(&rt, "center-label").rect;
    let trail = find(&rt, "trail-item").rect;
    assert!(
        row_r[0] >= lead[0] + lead[2] + 5.5,
        "composite center row left {} must clear leading right {}",
        row_r[0],
        lead[0] + lead[2]
    );
    assert!(
        row_r[0] + row_r[2] <= trail[0] - 5.5,
        "composite center row right {} must clear trailing left {}",
        row_r[0] + row_r[2],
        trail[0]
    );
    assert!(
        label_r[0] + label_r[2] <= row_r[0] + row_r[2] + 0.5,
        "inner truncating text must stay inside shrunk center row: label={label_r:?} row={row_r:?}"
    );
}

#[test]
fn asymmetric_tightness_slides_into_open_space_before_shrinking() {
    // Bar 600pt: leading occupies 14 + 220 = 234pt, trailing occupies 28 + 12 = 40pt.
    // Symmetric span around 300 would only allow 2 * (300 - 240) = 120pt, but 200pt fits cleanly
    // between leading (234 + 6 = 240) and trailing (600 - 40 - 6 = 554) without truncation.
    let rt = mount(
        State {
            insets: ChromeInsets::default(),
            leading_w: 220.0,
            trailing_w: 28.0,
            mode: Mode::CenterBox(200.0),
            ..State::default()
        },
        (600.0, 200.0),
    );
    let lead = find(&rt, "lead-item").rect;
    let center = find(&rt, "center-box").rect;
    let trail = find(&rt, "trail-item").rect;
    assert!((center[2] - 200.0).abs() <= 0.5, "center keeps full 200pt width before truncating: {center:?}");
    assert!(center[0] >= lead[0] + lead[2] + 5.5, "clears leading: lead={lead:?} center={center:?}");
    assert!(center[0] + center[2] <= trail[0] - 5.5, "clears trailing: center={center:?} trail={trail:?}");
}

#[test]
fn rtl_keeps_center_geometric_and_chrome_insets_on_their_physical_sides() {
    let rt = mount(
        State {
            insets: insets(38.0, 78.0, 138.0),
            leading_w: 160.0,
            trailing_w: 28.0,
            mode: Mode::CenterBox(100.0),
            rtl: true,
            ..State::default()
        },
        (1000.0, 200.0),
    );
    let lead = find(&rt, "lead-item").rect;
    let center = find(&rt, "center-box").rect;
    let trail = find(&rt, "trail-item").rect;
    assert!(
        (mid_x(center) - 500.0).abs() <= 0.5,
        "RTL center midpoint {} should sit at 500.0 (rect={center:?})",
        mid_x(center)
    );
    // In RTL, leading starts on physical right clearing trailing_inset (138) + leading_pad (14).
    assert!(
        ((lead[0] + lead[2]) - (1000.0 - 138.0 - 14.0)).abs() <= 0.5,
        "RTL leading clears right chrome inset + leading_pad: {lead:?}"
    );
    // Trailing sits on physical left clearing leading_inset (78) + trailing_pad (12).
    assert!(
        (trail[0] - (78.0 + 12.0)).abs() <= 0.5,
        "RTL trailing clears left chrome inset + trailing_pad: {trail:?}"
    );
}

#[test]
fn window_drag_and_interactive_controls_work_across_all_three_slots() {
    let mut rt = mount(
        State {
            insets: insets(40.0, 78.0, 0.0),
            leading_w: 80.0,
            trailing_w: 40.0,
            mode: Mode::Title("Document.md".into()),
            ..State::default()
        },
        (900.0, 200.0),
    );

    let title = find(&rt, "titlebar-title").rect;
    let lead = find(&rt, "lead-item").rect;
    let trail = find(&rt, "trail-item").rect;

    // Empty stretch between leading item and center drags the window.
    let gap_left_x = (lead[0] + lead[2] + title[0]) * 0.5;
    assert_eq!(probe_drag(&mut rt, gap_left_x, 20.0), Some(TitlebarAction::Drag), "empty leading wing drags window");

    // Empty stretch between center and trailing item drags the window.
    let gap_right_x = (title[0] + title[2] + trail[0]) * 0.5;
    assert_eq!(probe_drag(&mut rt, gap_right_x, 20.0), Some(TitlebarAction::Drag), "empty trailing wing drags window");

    // Plain title text drags the window.
    assert_eq!(probe_drag(&mut rt, mid_x(title), 20.0), Some(TitlebarAction::Drag), "plain title drags window");

    // Leading and trailing controls keep their presses and don't drag.
    rt.pointer_move(mid_x(lead), 20.0);
    rt.pointer_down(mid_x(lead), 20.0);
    rt.pointer_up(mid_x(lead), 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_titlebar_action(), None);
    assert_eq!(rt.state.lead_clicks, 1);

    rt.pointer_move(mid_x(trail), 20.0);
    rt.pointer_down(mid_x(trail), 20.0);
    rt.pointer_up(mid_x(trail), 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_titlebar_action(), None);
    assert_eq!(rt.state.trail_clicks, 1);

    // An interactive button in `.center(..)` keeps its presses and doesn't drag.
    let mut rt = mount(
        State {
            insets: insets(40.0, 78.0, 0.0),
            leading_w: 80.0,
            trailing_w: 40.0,
            mode: Mode::CenterButton,
            ..State::default()
        },
        (900.0, 200.0),
    );
    let btn = find(&rt, "center-btn").rect;
    assert!((mid_x(btn) - 450.0).abs() <= 0.5, "center button is centred: {btn:?}");
    rt.pointer_move(mid_x(btn), 20.0);
    rt.pointer_down(mid_x(btn), 20.0);
    rt.pointer_up(mid_x(btn), 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_titlebar_action(), None);
    assert_eq!(rt.state.center_clicks, 1);
}

#[test]
fn title_names_toolbar_for_a11y_and_tabs_mode_keeps_existing_structure() {
    let rt = mount(
        State {
            insets: ChromeInsets::default(),
            leading_w: 40.0,
            trailing_w: 40.0,
            mode: Mode::Title("Roadmap".into()),
            ..State::default()
        },
        (800.0, 200.0),
    );
    let tree = rt.accessibility_json();
    let bar = find_a11y(&tree, "titlebar").expect("titlebar in a11y tree");
    assert_eq!(bar["role"], "toolbar");
    assert_eq!(bar["name"], "Roadmap");

    // Existing `.tabs(..)` mode keeps `{key}-tabs` and exact padding layout.
    let rt = mount(
        State {
            insets: insets(38.0, 78.0, 138.0),
            leading_w: 40.0,
            trailing_w: 40.0,
            mode: Mode::Tabs,
            ..State::default()
        },
        (800.0, 200.0),
    );
    let tabs_slot = find(&rt, "titlebar-tabs").rect;
    let lead = find(&rt, "lead-item").rect;
    let trail = find(&rt, "trail-item").rect;
    assert!((lead[0] - (78.0 + 14.0)).abs() <= 0.5);
    assert!((tabs_slot[0] - (lead[0] + lead[2] + 6.0)).abs() <= 0.5);
    assert!(((trail[0] + trail[2]) - (800.0 - 138.0 - 12.0)).abs() <= 0.5);
}

#[test]
fn real_menu_buttons_and_empty_sides_and_top_padding_align_without_overlap() {
    #[derive(Default)]
    struct MenuState {
        long_title: bool,
        empty_leading: bool,
        tabs_then_center: bool,
    }
    fn menu_view(s: &MenuState, _: &mut Cx<MenuState>) -> El {
        let k = Kit::neutral(true);
        let mut bar = WindowTitlebar::from_insets(insets(36.0, 78.0, 138.0)).top_padding(8.0);
        if !s.empty_leading {
            for name in ["File", "Edit", "View", "Window", "Help"] {
                bar = bar.leading(Button::new(name).build(&k).key(format!("menu-{name}")));
            }
        }
        bar = bar.trailing(IconButton::new(k.glyph.close).label("Notifications").build(&k).key("bell"));
        let title = if s.long_title {
            "Very_Long_Document_Name_For_Menu_Bar_Clearance_Check_2026_Final.md"
        } else {
            "Notes.md"
        };
        bar = if s.tabs_then_center {
            bar.tabs(el().key("dropped-tabs").size(80.0, 20.0)).title(title)
        } else {
            bar.title(title)
        };
        col().w_full().h_full().child(bar.build(&k))
    }

    // Wide window: title centered geometrically, all three slots vertically aligned with top_padding.
    let mut rt = Runtime::new(MenuState { tabs_then_center: true, ..MenuState::default() }, menu_view, (1100.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        rt.elements().iter().all(|e| e.key.as_deref() != Some("dropped-tabs")),
        ".title(..) replaces earlier .tabs(..)"
    );
    let help = find(&rt, "menu-Help").rect;
    let title = find(&rt, "titlebar-title").rect;
    let bell = find(&rt, "bell").rect;
    assert!((mid_x(title) - 550.0).abs() <= 0.5, "menu titlebar centres title at 550.0: {title:?}");
    let mid_y = |r: [f32; 4]| r[1] + r[3] * 0.5;
    assert!((mid_y(title) - 22.0).abs() <= 1.0, "title centres in 28pt band below 8pt top_padding: {title:?}");
    assert!((mid_y(help) - mid_y(bell)).abs() <= 1.0, "leading and trailing share vertical midpoint: help={help:?} bell={bell:?}");

    // Narrow window with long title: menu buttons keep full width and never collide with title or bell.
    let help_w = help[2];
    rt.state.long_title = true;
    rt.set_viewport((640.0, 200.0), 1.0);
    rt.frame(0.0);
    let help_n = find(&rt, "menu-Help").rect;
    let title_n = find(&rt, "titlebar-title").rect;
    let bell_n = find(&rt, "bell").rect;
    assert!((help_n[2] - help_w).abs() <= 0.5, "menu button keeps width under tight window: {help_n:?}");
    assert!(title_n[0] >= help_n[0] + help_n[2] + 5.5, "title clears menu bar: help={help_n:?} title={title_n:?}");
    assert!(title_n[0] + title_n[2] <= bell_n[0] - 5.5, "title clears bell: title={title_n:?} bell={bell_n:?}");
    assert!(bell_n[0] + bell_n[2] <= 640.0 - 138.0 - 11.5, "bell clears Windows caption buttons: {bell_n:?}");

    // Empty leading side still clears macOS leading_inset + leading_pad when squeezed.
    rt.state.empty_leading = true;
    rt.set_viewport((380.0, 200.0), 1.0);
    rt.frame(0.0);
    let title_e = find(&rt, "titlebar-title").rect;
    let bell_e = find(&rt, "bell").rect;
    assert!(title_e[0] >= 78.0 + 14.0 + 5.5, "empty leading still clears macOS inset + pad: {title_e:?}");
    assert!(title_e[0] + title_e[2] <= bell_e[0] - 5.5, "title clears bell: title={title_e:?} bell={bell_e:?}");
}

#[test]
fn leading_past_midpoint_pushes_short_center_right_without_overlap() {
    // Leading occupies 14 + 260 = 274pt, past the 250pt midpoint of a 500pt window.
    let rt = mount(
        State {
            insets: ChromeInsets::default(),
            leading_w: 260.0,
            trailing_w: 28.0,
            mode: Mode::CenterBox(80.0),
            ..State::default()
        },
        (500.0, 200.0),
    );
    let lead = find(&rt, "lead-item").rect;
    let center = find(&rt, "center-box").rect;
    let trail = find(&rt, "trail-item").rect;
    assert!((center[2] - 80.0).abs() <= 0.5, "short center keeps width: {center:?}");
    assert!(center[0] >= lead[0] + lead[2] + 5.5, "center clears wide leading: lead={lead:?} center={center:?}");
    assert!(center[0] + center[2] <= trail[0] - 5.5, "center clears trailing: center={center:?} trail={trail:?}");
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}
