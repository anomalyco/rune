//! A small Settings window rendered entirely by Rune.

#![forbid(unsafe_code)]

mod chrome;
mod controls;
mod panes;

use rune::tok::{Theme, motion};
#[cfg(feature = "frame-profile")]
#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();
use rune::{
    App, AppHandle, AppSpec, Color, ColorScheme, MacColorSpace, MacWindowOptions, ResizeSync, Tx,
    WindowBackdrop, WindowOptions,
};

use controls::native_menu_items;
use panes::view;

pub(crate) const DEFAULT_FONT_ID: &str = "__default__";

struct Settings {
    appearance: ColorScheme,
    backdrop_enabled: bool,
    backdrop: WindowBackdrop,
    app_handle: Option<AppHandle<Settings>>,
    accent: usize,
    launch_at_login: bool,
    login_item_status: Option<rune::LoginItemStatus>,
    login_item_seq: u64,
    menu_bar: bool,
    sounds: bool,
    /// Slider position 0..1; animation speed is 2^(2v − 1), so the middle is 1×.
    speed: f32,
    reduce_motion: bool,
    sans_font: Option<String>,
    mono_font: Option<String>,
    sans_picker: rune_kit::ComboboxState,
    mono_picker: rune_kit::ComboboxState,
    about_open: bool,
    quit_confirm: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            appearance: ColorScheme::System,
            backdrop_enabled: false,
            backdrop: WindowBackdrop::None,
            app_handle: None,
            accent: 0,
            launch_at_login: true,
            login_item_status: None,
            login_item_seq: 0,
            menu_bar: true,
            sounds: false,
            speed: 0.5,
            reduce_motion: false,
            sans_font: None,
            mono_font: None,
            sans_picker: rune_kit::ComboboxState::default(),
            mono_picker: rune_kit::ComboboxState::default(),
            about_open: false,
            quit_confirm: false,
        }
    }
}

impl Settings {
    fn apply_fonts(&self, tx: &mut Tx) {
        // `"name"` with `\` and `"` escaped, then `tail`: one pass into one exact-size buffer.
        let quote = |name: &str, tail: &str| {
            let escapes = name.bytes().filter(|&b| matches!(b, b'\\' | b'"')).count();
            let mut out = String::with_capacity(name.len() + escapes + 2 + tail.len());
            out.push('"');
            for ch in name.chars() {
                if matches!(ch, '\\' | '"') {
                    out.push('\\');
                }
                out.push(ch);
            }
            out.push('"');
            out.push_str(tail);
            out
        };
        let sans = match &self.sans_font {
            Some(name) => quote(name, ", Inter"),
            None => "Inter".into(),
        };
        let mono = match &self.mono_font {
            Some(name) => quote(name, ", ui-monospace"),
            None => "ui-monospace".into(),
        };
        tx.set_font_families(sans, mono);
    }
}

pub(crate) fn apply_color_scheme(s: &mut Settings, scheme: ColorScheme, tx: &mut Tx) {
    s.appearance = scheme;
    tx.set_color_scheme(scheme);
    if let Some(handle) = &s.app_handle {
        handle.set_color_scheme(scheme);
    }
    tx.color_motion(motion::CALM);
}

pub(crate) fn toggle_launch_at_login(s: &mut Settings) {
    let target = !s.launch_at_login;
    s.launch_at_login = target;
    let Some(handle) = s.app_handle.clone() else { return };
    s.login_item_seq = s.login_item_seq.wrapping_add(1);
    let seq = s.login_item_seq;
    rune::task::spawn("settings login item", move || {
        let result = rune::set_login_item(target);
        handle.update_if(move |s, _| {
            if s.login_item_seq != seq {
                return false;
            }
            match result {
                Ok(status) => {
                    s.login_item_status = Some(status);
                    s.launch_at_login = status.is_enabled();
                }
                Err(_) => {
                    s.launch_at_login = !target;
                }
            }
            true
        });
    })
    .ok();
}

pub(crate) fn speed_of(v: f32) -> f32 {
    2f32.powf(v * 2.0 - 1.0)
}

#[test]
fn cancelling_the_speed_slider_restores_its_value_before_a_track_press() {
    let mut rt = rune::Runtime::new(Settings::default(), view, (620.0, 520.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("slider").unwrap();
    rt.pointer_down(x + 60.0, y);
    rt.pointer_move(x + 70.0, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.speed > 0.5);
    rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.speed, 0.5);
    rt.pointer_up(x + 70.0, y);
    rt.frame(0.0);
    assert_eq!(rt.state.speed, 0.5);
}

#[test]
fn about_and_quit_confirm_sheets_open_and_dismiss_on_escape() {
    let mut rt = rune::Runtime::new(Settings::default(), view, (620.0, 520.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.find("about-dialog").is_none());
    assert!(rt.find("quit-dialog").is_none());

    rt.update(|s, _| s.about_open = true);
    rt.frame(0.0);
    assert!(rt.find("about-dialog").is_some());
    rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
    rt.frame(0.0);
    assert!(!rt.state.about_open);

    rt.update(|s, _| s.quit_confirm = true);
    rt.frame(0.0);
    assert!(rt.find("quit-dialog").is_some());
    rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
    rt.frame(0.0);
    assert!(!rt.state.quit_confirm);
}

#[test]
fn font_picker_lists_installed_families_and_updates_slot() {
    let mut rt = rune::Runtime::new(Settings::default(), view, (620.0, 640.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.state.mono_picker.is_open());

    rt.update(|s, _| {
        s.mono_picker.step(rune_kit::ComboboxEvent::Toggle { current: Some(DEFAULT_FONT_ID) });
    });
    rt.frame(0.0);
    assert!(rt.state.mono_picker.is_open());

    if let Some(mono) = rune::text::installed_families().iter().find(|f| f.monospace()) {
        let name = mono.name().to_owned();
        rt.update(|s, tx| {
            s.mono_font = Some(name.clone());
            s.mono_picker.close();
            s.apply_fonts(tx);
        });
        rt.frame(0.0);
        assert_eq!(rt.state.mono_font.as_deref(), Some(mono.name()));
        assert!(!rt.state.mono_picker.is_open());
    }
}

#[test]
fn titlebar_reflects_window_maximized_and_full_screen_state() {
    let mut rt = rune::Runtime::new(Settings::default(), view, (620.0, 640.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    use rune::accesskit::Toggled;
    let node_state = |rt: &mut rune::Runtime<Settings>, key: &str| {
        let tree = rt.accessibility_tree();
        tree.nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some(key))
            .map(|(_, node)| (node.label().map(str::to_owned), node.toggled()))
    };
    assert_eq!(node_state(&mut rt, "window-state"), Some((Some("Window state: Windowed".into()), None)));
    assert_eq!(node_state(&mut rt, "window-maximize"), Some((Some("Maximize".into()), Some(Toggled::False))));
    assert_eq!(node_state(&mut rt, "window-full-screen"), Some((Some("Full screen".into()), Some(Toggled::False))));

    rt.set_maximized(true);
    rt.frame(1.0);
    assert_eq!(node_state(&mut rt, "window-state"), Some((Some("Window state: Maximized".into()), None)));
    assert_eq!(node_state(&mut rt, "window-maximize"), Some((Some("Restore".into()), Some(Toggled::True))));

    rt.set_full_screen(true);
    rt.frame(2.0);
    assert_eq!(node_state(&mut rt, "window-state"), Some((Some("Window state: Full screen".into()), None)));
    assert_eq!(node_state(&mut rt, "window-full-screen"), Some((Some("Exit full screen".into()), Some(Toggled::True))));

    rt.set_maximized(false);
    rt.set_full_screen(false);
    rt.frame(3.0);
    assert_eq!(node_state(&mut rt, "window-state"), Some((Some("Window state: Windowed".into()), None)));
    assert_eq!(node_state(&mut rt, "window-maximize"), Some((Some("Maximize".into()), Some(Toggled::False))));
    assert_eq!(node_state(&mut rt, "window-full-screen"), Some((Some("Full screen".into()), Some(Toggled::False))));
}

/// Everything a component needs to paint itself.
#[derive(Clone, Copy)]
pub(crate) struct Paint {
    pub(crate) t: Theme,
    pub(crate) accent: Color,
    pub(crate) hair: f32,
}

fn parse_backdrop_value(raw: &str) -> Option<WindowBackdrop> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("none") {
        Some(WindowBackdrop::None)
    } else if s.eq_ignore_ascii_case("blur") {
        Some(WindowBackdrop::Blur)
    } else if s.eq_ignore_ascii_case("mica") {
        Some(WindowBackdrop::Mica)
    } else if s.eq_ignore_ascii_case("mica-alt")
        || s.eq_ignore_ascii_case("mica_alt")
        || s.eq_ignore_ascii_case("micaalt")
    {
        Some(WindowBackdrop::MicaAlt)
    } else if s.eq_ignore_ascii_case("acrylic") {
        Some(WindowBackdrop::Acrylic)
    } else {
        None
    }
}

fn parse_backdrop_arg(args: &[String]) -> Option<WindowBackdrop> {
    let mut out = None;
    let mut i = 0;
    while i < args.len() {
        if let Some(val) = args[i].strip_prefix("--backdrop=") {
            if let Some(b) = parse_backdrop_value(val) {
                out = Some(b);
            }
        } else if args[i] == "--backdrop"
            && let Some(val) = args.get(i + 1)
            && let Some(b) = parse_backdrop_value(val)
        {
            out = Some(b);
            i += 1;
        }
        i += 1;
    }
    out
}

fn parse_resize_sync_arg(args: &[String]) -> ResizeSync {
    let parse_val = |v: &str| {
        let s = v.trim();
        if s == "1"
            || s.eq_ignore_ascii_case("true")
            || s.eq_ignore_ascii_case("yes")
            || s.eq_ignore_ascii_case("on")
        {
            Some(ResizeSync::On)
        } else if s == "0"
            || s.eq_ignore_ascii_case("false")
            || s.eq_ignore_ascii_case("no")
            || s.eq_ignore_ascii_case("off")
        {
            Some(ResizeSync::Off)
        } else if s.eq_ignore_ascii_case("auto") {
            Some(ResizeSync::Auto)
        } else {
            None
        }
    };
    let mut out = ResizeSync::Auto;
    let mut i = 0;
    while i < args.len() {
        if let Some(val) = args[i].strip_prefix("--resize-sync=") {
            if let Some(mode) = parse_val(val) { out = mode; }
        } else if args[i] == "--resize-sync" {
            if let Some(next) = args.get(i + 1).and_then(|v| parse_val(v)) {
                out = next;
                i += 1;
            } else {
                out = ResizeSync::On;
            }
        }
        i += 1;
    }
    out
}

fn parse_mac_color_space(value: Option<&str>) -> MacColorSpace {
    if value.is_some_and(|v| v.trim().eq_ignore_ascii_case("unmanaged")) { MacColorSpace::Unmanaged } else { MacColorSpace::Srgb }
}

fn main() {
    let spec = AppSpec::<Settings> {
        scenes: &[
            ("default", |_| {}),
            ("light", |s| s.appearance = ColorScheme::Light),
            ("dark", |s| s.appearance = ColorScheme::Dark),
            ("backdrop", |s| {
                s.backdrop_enabled = true;
                s.backdrop = WindowBackdrop::Mica;
            }),
            ("reduced-motion", |s| s.reduce_motion = true),
            ("toggles-off", |s| {
                s.launch_at_login = false;
                s.menu_bar = false;
                s.sounds = false;
            }),
            ("accent-pink", |s| s.accent = 2),
            ("slow", |s| s.speed = 0.0),
            ("fonts", |s| {
                s.mono_picker.step(rune_kit::ComboboxEvent::Toggle { current: Some(DEFAULT_FONT_ID) });
            }),
            ("about", |s| s.about_open = true),
            ("quit-confirm", |s| s.quit_confirm = true),
        ],
        ..AppSpec::new("Settings", (620.0, 640.0), Settings::default, view)
    };
    let color_space = parse_mac_color_space(rune::env::var("SETTINGS_MAC_COLOR_SPACE").as_deref());
    let cli_backdrop = parse_backdrop_arg(rune::extra_args());
    let cli_resize_sync = parse_resize_sync_arg(rune::extra_args());
    let mut base = App::new(spec)
        .color_scheme(ColorScheme::System)
        .resize_sync(cli_resize_sync);
    if let Some(backdrop) = cli_backdrop {
        base = base
            .window_options(WindowOptions::default().transparent(true))
            .window_backdrop(backdrop);
    }
    base = base.macos_window(MacWindowOptions::default().color_space(color_space));
    rune::set_app_id("dev.rune.settings");
    let app = native_menu_items().into_iter().fold(base, App::menu_item);
    let handle = app.handle();
    let ready_handle = handle.clone();
    app.init(move || Settings {
        app_handle: Some(handle),
        backdrop_enabled: cli_backdrop.is_some(),
        backdrop: cli_backdrop.unwrap_or(WindowBackdrop::None),
        ..Settings::default()
    })
    .on_ready(move |_| {
        let handle = ready_handle.clone();
        rune::task::spawn("settings login item status", move || {
            let status = rune::login_item_status();
            handle.update(move |s, tx| {
                if s.login_item_seq == 0 {
                    s.login_item_status = Some(status);
                    if status.is_supported() {
                        s.launch_at_login = status.is_enabled();
                    }
                    tx.instant();
                }
            });
        })
        .ok();
    })
    .run();
}

#[test]
fn parse_resize_sync_cli_flag_handles_all_variants() {
    assert_eq!(parse_resize_sync_arg(&[]), ResizeSync::Auto);
    assert_eq!(parse_resize_sync_arg(&["--resize-sync".into()]), ResizeSync::On);
    assert_eq!(parse_resize_sync_arg(&["--resize-sync=on".into()]), ResizeSync::On);
    assert_eq!(parse_resize_sync_arg(&["--resize-sync=off".into()]), ResizeSync::Off);
    assert_eq!(parse_resize_sync_arg(&["--resize-sync=auto".into()]), ResizeSync::Auto);
    assert_eq!(parse_resize_sync_arg(&["--resize-sync".into(), "off".into()]), ResizeSync::Off);
    assert_eq!(parse_resize_sync_arg(&["--resize-sync".into(), "--backdrop".into()]), ResizeSync::On);
    assert_eq!(parse_resize_sync_arg(&["--resize-sync=unknown".into()]), ResizeSync::Auto);
}

#[test]
fn parse_backdrop_cli_flag_handles_all_variants() {
    assert_eq!(parse_backdrop_arg(&[]), None);
    assert_eq!(parse_backdrop_arg(&["--backdrop".into(), "none".into()]), Some(WindowBackdrop::None));
    assert_eq!(parse_backdrop_arg(&["--backdrop".into(), "mica".into()]), Some(WindowBackdrop::Mica));
    assert_eq!(parse_backdrop_arg(&["--backdrop=mica-alt".into()]), Some(WindowBackdrop::MicaAlt));
    assert_eq!(parse_backdrop_arg(&["--backdrop".into(), "ACRYLIC".into()]), Some(WindowBackdrop::Acrylic));
    assert_eq!(parse_backdrop_arg(&["--backdrop".into(), "blur".into()]), Some(WindowBackdrop::Blur));
    assert_eq!(parse_backdrop_arg(&["--backdrop=BLUR".into()]), Some(WindowBackdrop::Blur));
    assert_eq!(parse_backdrop_arg(&["--backdrop".into(), "unknown".into()]), None);
}

#[test]
fn backdrop_switcher_updates_state_and_cx_window_backdrop_controls_status() {
    // Default view omits the opt-in backdrop row so existing snaps remain unchanged.
    let mut default_rt = rune::Runtime::new(Settings::default(), view, (620.0, 520.0), rune::Env::new(true, 1.0));
    default_rt.frame(0.0);
    assert!(default_rt.find("backdrop-status").is_none());

    // Opt-in backdrop mode displays the switcher and reacts to Cx::window_backdrop().
    let mut rt = rune::Runtime::new(
        Settings { backdrop_enabled: true, ..Settings::default() },
        view,
        (620.0, 640.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let status_label = |rt: &mut rune::Runtime<Settings>| {
        rt.accessibility_tree()
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some("backdrop-status"))
            .and_then(|(_, node)| node.label().map(str::to_owned))
    };
    assert_eq!(status_label(&mut rt), Some("Window backdrop: Inactive".into()));

    let (x, y) = rt.find("backdrop-Mica").expect("Mica backdrop segment");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.backdrop, WindowBackdrop::Mica);
    assert_eq!(status_label(&mut rt), Some("Window backdrop: Inactive".into()));

    rt.set_window_backdrop(WindowBackdrop::Mica);
    rt.frame(1.0);
    assert_eq!(status_label(&mut rt), Some("Window backdrop: Active: Mica".into()));

    rt.set_window_backdrop(WindowBackdrop::MicaAlt);
    rt.frame(2.0);
    assert_eq!(status_label(&mut rt), Some("Window backdrop: Active: Mica Alt".into()));

    rt.set_window_backdrop(WindowBackdrop::None);
    rt.frame(3.0);
    assert_eq!(status_label(&mut rt), Some("Window backdrop: Inactive".into()));

    // Capability query reports Wayland Blur support even while WindowBackdrop::None is active.
    rt.set_window_backdrop_supported(WindowBackdrop::Blur, true);
    rt.frame(4.0);
    assert_eq!(status_label(&mut rt), Some("Window backdrop: Blur supported".into()));

    rt.set_window_backdrop(WindowBackdrop::Blur);
    rt.frame(5.0);
    assert_eq!(status_label(&mut rt), Some("Window backdrop: Active: Blur".into()));
}

#[test]
fn appearance_picker_switches_color_scheme_and_updates_accessibility_state() {
    let mut rt = rune::Runtime::new(Settings::default(), view, (620.0, 520.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.appearance, ColorScheme::System);

    for (label, expected) in [
        ("Light", ColorScheme::Light),
        ("Dark", ColorScheme::Dark),
        ("System", ColorScheme::System),
    ] {
        let (x, y) = rt.find(label).expect("appearance segment");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.appearance, expected);
        let tree = rt.accessibility_tree();
        let selected = tree.nodes.iter().find(|(_, n)| n.label() == Some(label)).expect("segment a11y node");
        assert_eq!(selected.1.toggled(), Some(rune::accesskit::Toggled::True));
    }
}

#[test]
fn launch_at_login_toggle_updates_state_and_shows_approval_hint() {
    let mut rt = rune::Runtime::new(Settings::default(), view, (620.0, 640.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.launch_at_login);
    let (x, y) = rt.find("login").expect("login toggle row");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(!rt.state.launch_at_login);

    rt.update(|s, _| s.login_item_status = Some(rune::LoginItemStatus::RequiresApproval));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let row = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("login")).expect("login a11y node");
    assert_eq!(row.1.label(), Some("Launch at login (needs approval in System Settings)"));
}

#[cfg(test)]
#[test]
fn mac_color_space_env_parser_defaults_to_srgb_and_accepts_unmanaged() {
    assert_eq!(parse_mac_color_space(None), MacColorSpace::Srgb);
    assert_eq!(parse_mac_color_space(Some("")), MacColorSpace::Srgb);
    assert_eq!(parse_mac_color_space(Some("srgb")), MacColorSpace::Srgb);
    assert_eq!(parse_mac_color_space(Some("unmanaged")), MacColorSpace::Unmanaged);
    assert_eq!(parse_mac_color_space(Some(" UNMANAGED ")), MacColorSpace::Unmanaged);
}
