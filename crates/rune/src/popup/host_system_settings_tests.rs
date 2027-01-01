//! Tests that `PopupHost` popups inherit and live-sync the parent window's system accessibility
//! and preference settings (#14036).

use std::cell::RefCell;
use std::rc::Rc;

use crate::{
    App, AppSpec, Color, Cx, El, Env, HourCycle, Runtime, SharedWindowSpec, SystemContrast, el,
};

use super::super::super::{PopupHost, PopupId, PopupOutcome, PopupPlacement, PopupSpec};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Observed {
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
    screen_reader: bool,
    hour_cycle: HourCycle,
}

impl Observed {
    fn from_cx<S: 'static>(cx: &Cx<S>) -> Self {
        Self {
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
            screen_reader: cx.system_screen_reader(),
            hour_cycle: cx.system_hour_cycle(),
        }
    }
}

fn sample_contrast() -> SystemContrast {
    let black = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
    let white = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    let accent = Color { r: 0.0, g: 0.8, b: 1.0, a: 1.0 };
    let gray = Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 };
    SystemContrast {
        window: black,
        text: white,
        highlight: accent,
        highlight_text: black,
        disabled: gray,
        button: black,
        button_text: white,
        link: accent,
    }
}

fn plain_spec() -> PopupSpec {
    PopupSpec::new(PopupPlacement::at_point(20.0, 60.0, (160.0, 80.0)))
        .dismiss_on_outside_click(false)
        .dismiss_on_parent_deactivate(false)
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
}

fn apply_custom<S: 'static>(rt: &mut Runtime<S>, contrast: SystemContrast) {
    rt.set_system_reduced_motion(true);
    rt.set_system_text_scale(1.5);
    rt.set_system_increased_contrast(true);
    rt.set_system_reduced_transparency(true);
    rt.set_system_contrast(Some(contrast));
    rt.core_mut().set_system_double_click_interval(0.32);
    rt.set_system_caret_blink(Some((0.4, 0.25)));
    rt.set_bold_text(true);
    rt.set_button_shapes(true);
    rt.set_differentiate_without_color(true);
    rt.set_invert_colors(true);
    rt.set_natural_scrolling(Some(false));
    rt.set_system_screen_reader(true);
    rt.set_full_keyboard_access(false);
    rt.set_system_hour_cycle(HourCycle::H12);
}

#[test]
fn shared_popup_inherits_and_live_syncs_parent_system_settings() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        popup: Option<PopupId>,
        seen: Rc<RefCell<Option<Observed>>>,
    }

    fn win_view(_: &State, _: &mut Cx<State>) -> El {
        // Intentionally does not read `system_screen_reader` so the test also verifies a popup
        // reading it still rebuilds when the parent's flag flips.
        el().w_full().h_full()
    }

    fn popup_view(s: &State, cx: &mut Cx<State>) -> El {
        *s.seen.borrow_mut() = Some(Observed::from_cx(cx));
        el().w_full().h_full()
    }

    let contrast = sample_contrast();
    let app = App::new(AppSpec::new("popup-sys", (300.0, 200.0), State::default, win_view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((300.0, 200.0), Env::default());
    apply_custom(&mut rt, contrast);
    settle(&mut rt);

    // Open after the parent already holds non-default settings: inherited on the very first build.
    rt.update(|s, _| {
        if let PopupOutcome::Native(h) = s.host.open_shared(&plain_spec(), popup_view) {
            s.popup = Some(h.id());
        }
    });
    settle(&mut rt);

    let id = rt.state.popup.expect("shared popup opened");
    let expected = Observed {
        reduced_motion: true,
        text_scale: 1.5,
        increased_contrast: true,
        reduced_transparency: true,
        contrast: Some(contrast),
        double_click_interval: 0.32,
        bold_text: true,
        button_shapes: true,
        differentiate_without_color: true,
        invert_colors: true,
        natural_scrolling: Some(false),
        screen_reader: true,
        hour_cycle: HourCycle::H12,
    };
    assert_eq!(*rt.state.seen.borrow(), Some(expected));
    {
        let core = rt.state.host.content_core_mut(id).expect("popup core");
        assert_eq!(core.system_caret_blink_secs(), Some((0.4, 0.25)));
        assert!(!core.kbd.full_keyboard_access);
    }

    // Live updates while the popup stays open rebuild the popup view with the new values.
    rt.set_system_reduced_motion(false);
    rt.set_system_text_scale(2.0);
    rt.set_system_increased_contrast(false);
    rt.set_system_reduced_transparency(false);
    rt.set_system_contrast(None);
    rt.core_mut().set_system_double_click_interval(0.75);
    rt.set_system_caret_blink(None);
    rt.set_bold_text(false);
    rt.set_button_shapes(false);
    rt.set_differentiate_without_color(false);
    rt.set_invert_colors(false);
    rt.set_natural_scrolling(Some(true));
    rt.set_full_keyboard_access(true);
    rt.set_system_hour_cycle(HourCycle::H24);
    rt.frame(1.0 / 60.0);

    assert_eq!(
        *rt.state.seen.borrow(),
        Some(Observed {
            reduced_motion: false,
            text_scale: 2.0,
            increased_contrast: false,
            reduced_transparency: false,
            contrast: None,
            double_click_interval: 0.75,
            bold_text: false,
            button_shapes: false,
            differentiate_without_color: false,
            invert_colors: false,
            natural_scrolling: Some(true),
            screen_reader: true,
            hour_cycle: HourCycle::H24,
        })
    );
    {
        let core = rt.state.host.content_core_mut(id).expect("popup core");
        assert_eq!(core.system_caret_blink_secs(), None);
        assert!(core.kbd.full_keyboard_access);
    }

    // Flipping `system_screen_reader` alone still rebuilds the popup even though the parent view
    // never read it (so the parent does not commit).
    rt.set_system_screen_reader(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen.borrow().map(|o| o.screen_reader), Some(false));
}

#[test]
fn popup_opened_before_first_frame_and_stateful_popup_receive_parent_settings() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        seen: Rc<RefCell<Option<(bool, f32, bool, bool)>>>,
    }

    struct Local {
        seen: Rc<RefCell<Option<(bool, f32, bool, bool)>>>,
    }

    fn win_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    fn local_view(s: &Local, cx: &mut Cx<Local>) -> El {
        *s.seen.borrow_mut() = Some((
            cx.system_reduced_motion(),
            cx.system_text_scale(),
            cx.system_increased_contrast(),
            cx.system_reduced_transparency(),
        ));
        el().w_full().h_full()
    }

    let app = App::new(AppSpec::new("popup-stateful-sys", (300.0, 200.0), State::default, win_view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((300.0, 200.0), Env::default());
    rt.set_system_reduced_motion(true);
    rt.set_system_text_scale(1.25);
    rt.set_system_increased_contrast(true);
    rt.set_system_reduced_transparency(true);

    // Open a non-shared stateful popup before the first parent frame syncs the host.
    let seen = rt.state.seen.clone();
    let outcome = rt.state.host.open_stateful(&plain_spec(), |_| Local { seen }, local_view);
    assert!(matches!(outcome, PopupOutcome::Native(_)));

    rt.frame(1.0 / 60.0);
    let _ = rt.state.host.poll_events();
    assert_eq!(*rt.state.seen.borrow(), Some((true, 1.25, true, true)));

    // Live change flushes the mapped stateful popup even when no shared popup was ever opened.
    rt.set_system_text_scale(1.75);
    rt.set_system_reduced_motion(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(*rt.state.seen.borrow(), Some((false, 1.75, true, true)));
}

#[test]
fn shared_window_popup_host_tracks_its_own_window_system_settings() {
    #[derive(Default)]
    struct State {
        hosts: [PopupHost; 2],
        seen: [Rc<RefCell<Option<(bool, f32, bool, bool)>>>; 2],
    }

    fn win_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    fn popup_view<const N: usize>(s: &State, cx: &mut Cx<State>) -> El {
        *s.seen[N].borrow_mut() = Some((
            cx.system_reduced_motion(),
            cx.system_text_scale(),
            cx.system_increased_contrast(),
            cx.system_reduced_transparency(),
        ));
        el().w_full().h_full()
    }

    let mut app = App::new(AppSpec::new("first", (300.0, 200.0), State::default, win_view))
        .popup_host(|s| &mut s.hosts[0]);
    let _second = app.shared_window(
        SharedWindowSpec::new("second", "Second", (300.0, 200.0), win_view)
            .popup_host(|s| &mut s.hosts[1]),
    );

    let mut rt = app.headless_runtime((300.0, 200.0), Env::default());
    rt.set_system_text_scale(1.25);
    rt.with_window("second", |w| {
        w.set_system_reduced_motion(true);
        w.set_system_text_scale(1.5);
        w.set_system_increased_contrast(true);
        w.set_system_reduced_transparency(true);
    })
    .expect("second window");

    rt.update(|s, _| {
        assert!(matches!(s.hosts[0].open_shared(&plain_spec(), popup_view::<0>), PopupOutcome::Native(_)));
        assert!(matches!(s.hosts[1].open_shared(&plain_spec(), popup_view::<1>), PopupOutcome::Native(_)));
    });
    settle(&mut rt);
    rt.with_window("second", settle).expect("second window");

    assert_eq!(*rt.state.seen[0].borrow(), Some((false, 1.25, false, false)));
    assert_eq!(*rt.state.seen[1].borrow(), Some((true, 1.5, true, true)));

    // Updating the secondary window propagates only to its own open popup.
    rt.with_window("second", |w| {
        w.set_system_text_scale(2.0);
        w.set_system_reduced_transparency(false);
        w.frame(1.0 / 60.0);
    })
    .expect("second window");
    assert_eq!(*rt.state.seen[0].borrow(), Some((false, 1.25, false, false)));
    assert_eq!(*rt.state.seen[1].borrow(), Some((true, 2.0, true, false)));
}
