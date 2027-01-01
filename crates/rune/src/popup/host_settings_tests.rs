//! Tests verifying `PopupHost` popups inherit the parent window's system & accessibility
//! preferences on open, follow live updates while open, and sample OS preferences on standalone
//! native hosts without leaking OS settings into headless/simulated tests (#14036).

use std::cell::RefCell;
use std::rc::Rc;

use crate::platform::caret_blink::CaretBlinkTiming;
use crate::{
    App, AppSpec, Color, Cx, El, Env, HourCycle, PopupHost, PopupId, PopupOutcome, PopupPlacement,
    PopupSpec, ScrollBars, SharedWindowSpec, SystemAccent, SystemContrast, el, text,
};

#[derive(Clone, Debug, PartialEq)]
struct ObservedSettings {
    dark: bool,
    reduced_motion: bool,
    text_scale: f32,
    increased_contrast: bool,
    reduced_transparency: bool,
    contrast: Option<SystemContrast>,
    double_click_interval: f64,
    bold_text: bool,
    button_shapes: bool,
    differentiate_without_color: bool,
    invert_colors: bool,
    natural_scrolling: Option<bool>,
    accent: Color,
    scroll_bars: ScrollBars,
    hour_cycle: HourCycle,
    languages: Vec<String>,
    screen_reader: bool,
    touch_controls: bool,
}

fn observe<S>(cx: &mut Cx<S>) -> ObservedSettings {
    ObservedSettings {
        dark: cx.system_dark(),
        reduced_motion: cx.system_reduced_motion(),
        text_scale: cx.system_text_scale(),
        increased_contrast: cx.system_increased_contrast(),
        reduced_transparency: cx.system_reduced_transparency(),
        contrast: cx.system_contrast(),
        double_click_interval: cx.double_click_interval(),
        bold_text: cx.bold_text(),
        button_shapes: cx.button_shapes(),
        differentiate_without_color: cx.differentiate_without_color(),
        invert_colors: cx.invert_colors(),
        natural_scrolling: cx.natural_scrolling(),
        accent: cx.accent(),
        scroll_bars: cx.scroll_bars(),
        hour_cycle: cx.system_hour_cycle(),
        languages: cx.system_languages().to_vec(),
        screen_reader: cx.system_screen_reader(),
        touch_controls: cx.touch_controls(),
    }
}

fn sample_contrast() -> SystemContrast {
    let fg = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    let bg = Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 };
    let hi = Color { r: 0.2, g: 0.7, b: 0.9, a: 1.0 };
    SystemContrast {
        window: bg,
        text: fg,
        highlight: hi,
        highlight_text: bg,
        disabled: Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 },
        button: bg,
        button_text: fg,
        link: hi,
    }
}

#[test]
fn shared_popup_inherits_parent_system_settings_on_open_and_follows_live_changes() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        popup: Option<PopupId>,
        window_seen: RefCell<Option<ObservedSettings>>,
        popup_seen: RefCell<Vec<ObservedSettings>>,
    }

    fn window_view(s: &State, cx: &mut Cx<State>) -> El {
        *s.window_seen.borrow_mut() = Some(observe(cx));
        el().w_full().h_full().child(text("window"))
    }

    fn popup_view(s: &State, cx: &mut Cx<State>) -> El {
        s.popup_seen.borrow_mut().push(observe(cx));
        el().w_full().h_full().child(text("popup"))
    }

    let app = App::new(AppSpec::new(
        "popup-system-settings",
        (400.0, 300.0),
        State::default,
        window_view,
    ))
    .popup_host(|s| &mut s.host);

    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    rt.frame(1.0 / 60.0);

    // Confirm headless defaults stay clean before any mutation.
    let initial = rt.state.window_seen.borrow().clone().expect("window built");
    assert!(initial.dark);
    assert!(!initial.reduced_motion);
    assert_eq!(initial.text_scale, 1.0);
    assert!(!initial.increased_contrast);
    assert!(!initial.reduced_transparency);
    assert_eq!(initial.contrast, None);
    assert_eq!(initial.double_click_interval, 0.5);

    // Configure non-default system settings on the parent window before opening the popup.
    let contrast = sample_contrast();
    let accent = SystemAccent::new(
        Color { r: 0.9, g: 0.2, b: 0.3, a: 1.0 },
        Color { r: 0.8, g: 0.3, b: 0.4, a: 1.0 },
    );
    rt.set_system_dark(false);
    rt.set_system_reduced_motion(true);
    rt.set_system_text_scale(1.5);
    rt.set_system_increased_contrast(true);
    rt.set_system_reduced_transparency(true);
    rt.set_system_contrast(Some(contrast));
    rt.set_system_caret_blink(None);
    rt.core_mut().set_system_double_click_interval(0.35);
    rt.set_bold_text(true);
    rt.set_button_shapes(true);
    rt.set_differentiate_without_color(true);
    rt.set_invert_colors(true);
    rt.set_natural_scrolling(Some(false));
    rt.set_full_keyboard_access(false);
    rt.set_system_accent(accent);
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_system_hour_cycle(HourCycle::H24);
    rt.set_languages(["de-DE"]);
    rt.set_system_screen_reader(true);
    rt.set_touch_controls(true);
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| {
        let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 60.0, (160.0, 80.0)))
            .dismiss_on_outside_click(false);
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
            s.popup = Some(h.id());
        }
    });
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }

    let id = rt.state.popup.expect("shared popup opened");
    let expected_open = rt.state.window_seen.borrow().clone().expect("window observed");
    assert!(!expected_open.dark);
    assert!(expected_open.reduced_motion);
    assert_eq!(expected_open.text_scale, 1.5);
    assert!(expected_open.increased_contrast);
    assert!(expected_open.reduced_transparency);
    assert_eq!(expected_open.contrast, Some(contrast));
    assert_eq!(expected_open.double_click_interval, 0.35);

    {
        let seen_on_open = rt.state.popup_seen.borrow();
        assert!(!seen_on_open.is_empty(), "popup view must have run");
        assert_eq!(
            seen_on_open[0], expected_open,
            "popup's very first view pass must see the parent window's system settings"
        );
    }

    {
        let core = rt.state.host.content_core_mut(id).expect("popup core");
        assert_eq!(core.host.system_caret_blink, None);
        assert!(!core.kbd.full_keyboard_access);
    }

    // Mutate system settings on the parent while the popup is open and verify it follows.
    let before_count = rt.state.popup_seen.borrow().len();
    rt.set_system_dark(true);
    rt.set_system_reduced_motion(false);
    rt.set_system_text_scale(1.25);
    rt.set_system_increased_contrast(false);
    rt.set_system_reduced_transparency(false);
    rt.set_system_contrast(None);
    rt.set_system_caret_blink(Some((0.4, 0.4)));
    rt.core_mut().set_system_double_click_interval(0.6);
    rt.set_bold_text(false);
    rt.set_button_shapes(false);
    rt.set_differentiate_without_color(false);
    rt.set_invert_colors(false);
    rt.set_natural_scrolling(Some(true));
    rt.set_full_keyboard_access(true);
    rt.set_system_accent(SystemAccent::DEFAULT);
    rt.set_system_scroll_bars(ScrollBars::WhenScrolling);
    rt.set_system_hour_cycle(HourCycle::H12);
    rt.set_languages(["fr-FR"]);
    rt.set_system_screen_reader(false);
    rt.set_touch_controls(false);
    rt.frame(1.0 / 60.0);

    let expected_live = rt.state.window_seen.borrow().clone().expect("window updated");
    {
        let seen_after = rt.state.popup_seen.borrow();
        assert!(
            seen_after.len() > before_count,
            "popup must rebuild when parent system settings change"
        );
        assert_eq!(
            seen_after.last().unwrap(),
            &expected_live,
            "open popup must follow live parent system setting changes"
        );
    }

    {
        let core = rt.state.host.content_core_mut(id).expect("popup core");
        assert_eq!(
            core.host.system_caret_blink,
            Some(CaretBlinkTiming { on: 0.4, off: 0.4 })
        );
        assert!(core.kbd.full_keyboard_access);
    }
}

#[test]
fn stateful_and_secondary_window_popups_inherit_and_follow_parent_settings() {
    #[derive(Default)]
    struct State {
        hosts: [PopupHost; 2],
        stateful_id: Option<PopupId>,
        secondary_id: Option<PopupId>,
        secondary_seen: RefCell<Vec<(bool, f32, bool, bool)>>,
    }

    struct LocalPopup {
        seen: Rc<RefCell<Vec<(bool, f32, bool, bool)>>>,
    }

    fn main_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    fn stateful_popup_view(s: &LocalPopup, cx: &mut Cx<LocalPopup>) -> El {
        s.seen.borrow_mut().push((
            cx.system_reduced_motion(),
            cx.system_text_scale(),
            cx.system_increased_contrast(),
            cx.system_reduced_transparency(),
        ));
        el().w_full().h_full().child(text("stateful"))
    }

    fn secondary_popup_view(s: &State, cx: &mut Cx<State>) -> El {
        s.secondary_seen.borrow_mut().push((
            cx.system_reduced_motion(),
            cx.system_text_scale(),
            cx.system_increased_contrast(),
            cx.system_reduced_transparency(),
        ));
        el().w_full().h_full().child(text("secondary"))
    }

    let stateful_seen = Rc::new(RefCell::new(Vec::new()));

    let mut app = App::new(AppSpec::new(
        "popup-multi-settings",
        (360.0, 240.0),
        State::default,
        main_view,
    ))
    .popup_host(|s| &mut s.hosts[0]);
    let _sec = app.shared_window(
        SharedWindowSpec::new("secondary", "Secondary", (320.0, 200.0), main_view)
            .popup_host(|s: &mut State| &mut s.hosts[1]),
    );

    let mut rt = app.headless_runtime((360.0, 240.0), Env::default());

    // Give main window and secondary window distinct system settings.
    rt.set_system_reduced_motion(true);
    rt.set_system_text_scale(1.5);
    rt.set_system_increased_contrast(true);
    rt.set_system_reduced_transparency(false);
    rt.frame(1.0 / 60.0);

    rt.with_window("secondary", |w| {
        w.set_system_reduced_motion(false);
        w.set_system_text_scale(1.75);
        w.set_system_increased_contrast(false);
        w.set_system_reduced_transparency(true);
        w.frame(1.0 / 60.0);
    })
    .expect("secondary window");

    let st_ref = Rc::clone(&stateful_seen);
    rt.update(move |s, _| {
        let spec = PopupSpec::new(PopupPlacement::at_point(10.0, 10.0, (140.0, 60.0)))
            .dismiss_on_outside_click(false);
        if let PopupOutcome::Native(h) = s.hosts[0].open_stateful(
            &spec,
            |_| LocalPopup { seen: Rc::clone(&st_ref) },
            stateful_popup_view,
        ) {
            s.stateful_id = Some(h.id());
        }
        if let PopupOutcome::Native(h) = s.hosts[1].open_shared(&spec, secondary_popup_view) {
            s.secondary_id = Some(h.id());
        }
    });
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
        rt.with_window("secondary", |w| {
            w.frame(1.0 / 60.0);
        })
        .expect("secondary window");
        let _ = rt.state.hosts[0].poll_events();
    }

    assert!(rt.state.stateful_id.is_some());
    assert!(rt.state.secondary_id.is_some());
    assert_eq!(stateful_seen.borrow().first(), Some(&(true, 1.5, true, false)));
    assert_eq!(
        rt.state.secondary_seen.borrow().first(),
        Some(&(false, 1.75, false, true))
    );

    // Live change on the secondary window updates its shared popup without affecting main's popup.
    rt.with_window("secondary", |w| {
        w.set_system_reduced_motion(true);
        w.set_system_text_scale(2.0);
        w.frame(1.0 / 60.0);
    })
    .expect("secondary window");
    assert_eq!(
        rt.state.secondary_seen.borrow().last(),
        Some(&(true, 2.0, false, true))
    );
    assert_eq!(stateful_seen.borrow().last(), Some(&(true, 1.5, true, false)));

    // Live change on the main window updates its stateful popup on poll_events.
    rt.set_system_reduced_transparency(true);
    rt.frame(1.0 / 60.0);
    let _ = rt.state.hosts[0].poll_events();
    assert_eq!(stateful_seen.borrow().last(), Some(&(true, 1.5, true, true)));
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn standalone_native_preferences_sample_os_overrides_while_simulated_keeps_defaults() {
    use crate::platform::preferences::test_overrides as pref_overrides;
    use crate::platform::text_scale::test_overrides as scale_overrides;

    let _scale = scale_overrides::set(1.5);
    let _contrast = pref_overrides::set_contrast(Some(sample_contrast()), true);
    let _trans = pref_overrides::set_reduced_transparency(true);
    let _bold = pref_overrides::set_bold_text(true);

    // Simulated headless standalone host must stay deterministic and ignore live OS overrides.
    let mut host = PopupHost::simulated((300.0, 200.0));
    let spec = PopupSpec::new(PopupPlacement::at_point(10.0, 10.0, (120.0, 60.0)))
        .dismiss_on_outside_click(false);
    let h = host
        .open_with(&spec, |_, _| el().w_full().h_full())
        .into_handle()
        .expect("simulated popup");
    let _ = host.poll_events();
    {
        let core = host.content_core_mut(h.id()).expect("popup core");
        assert_eq!(core.system_text_scale(), 1.0);
        assert!(!core.system_increased_contrast());
        assert!(!core.system_reduced_transparency());
        assert!(!core.bold_text());
    }

    // Native preference sampling picks up the active OS preferences on creation and cached poll.
    assert!(host.sample_native_preferences_for_test(h.id(), false));
    {
        let core = host.content_core_mut(h.id()).expect("popup core");
        assert_eq!(core.system_text_scale(), 1.5);
        assert!(core.system_increased_contrast());
        assert!(core.system_reduced_transparency());
        assert!(core.bold_text());
    }

    let _scale2 = scale_overrides::set(1.75);
    assert!(host.sample_native_preferences_for_test(h.id(), true));
    assert!(
        !host.sample_native_preferences_for_test(h.id(), true),
        "unchanged cached preferences must not dirty the popup again"
    );
    {
        let core = host.content_core_mut(h.id()).expect("popup core");
        assert_eq!(core.system_text_scale(), 1.75);
    }
}
