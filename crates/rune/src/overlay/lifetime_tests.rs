use super::super::{KeyPolicy, Overlay, OverlayOptions, OverlaySpec, Presence};
use crate::{AppSpec, Cx, El, el};

fn view(_: &Vec<bool>, _: &mut Cx<Vec<bool>>) -> El { el().size(20.0, 20.0) }

fn overlay(keys: KeyPolicy) -> Overlay<Vec<bool>> {
    let app = AppSpec::new("launcher", (40.0, 20.0), Vec::new, view);
    let spec = OverlaySpec::new("launcher", app.size, view)
        .options(OverlayOptions { keys, ..Default::default() })
        .on_focus(|seen: &mut Vec<bool>, focused, _| seen.push(focused));
    let (mut overlay, _) = Overlay::new(spec, Vec::new(), &app);
    overlay.rt.frame(0.0);
    overlay
}

/// A Wayland surface is destroyed on hide without `wl_keyboard.leave`: the hide reports the
/// blur, so the next show's `wl_keyboard.enter` is heard as a focus change again.
#[test]
fn a_focused_key_taking_overlay_blurs_on_hide_and_hears_the_next_shows_focus() {
    for keys in [KeyPolicy::OnDemand, KeyPolicy::Exclusive] {
        let mut overlay = overlay(keys);
        for _ in 0..2 {
            overlay.presence = Presence::Shown { occluded: false };
            overlay.rt.window_focus(true);
            overlay.rt.frame(0.0);
            overlay.hide();
            overlay.rt.frame(0.0);
        }
        assert_eq!(overlay.rt.state, [true, false, true, false], "{keys:?}");
    }
}

/// An overlay that never had focus hears no blur when it hides.
#[test]
fn an_unfocused_overlay_hears_no_blur_on_hide() {
    for keys in [KeyPolicy::None, KeyPolicy::OnDemand, KeyPolicy::Exclusive] {
        let mut overlay = overlay(keys);
        overlay.presence = Presence::Shown { occluded: false };
        overlay.rt.frame(0.0);
        overlay.hide();
        overlay.rt.frame(0.0);
        assert!(overlay.rt.state.is_empty(), "{keys:?}");
    }
}

/// An `on_focus(false)` handler that closes the overlay on blur must not leave a stale
/// `Shell::Close` behind when the overlay is already hiding (including during a macOS or Windows
/// fade-out, where `hidden_input` does not advance), and a native `Focused(false)` that follows
/// must neither repeat `on_focus(false)` nor re-hide the overlay.
#[test]
fn shell_close_from_hide_blur_does_not_linger_or_abort_a_fade() {
    for keys in [KeyPolicy::OnDemand, KeyPolicy::Exclusive] {
        let app = AppSpec::new("launcher", (40.0, 20.0), Vec::new, view);
        let spec = OverlaySpec::new("launcher", app.size, view)
            .options(OverlayOptions { keys, ..Default::default() })
            .on_focus(|seen: &mut Vec<bool>, focused, tx| {
                seen.push(focused);
                if !focused { tx.close_window(); }
            });
        let (mut overlay, _) = Overlay::new(spec, Vec::new(), &app);
        overlay.rt.frame(0.0);

        // Immediate hide while focused.
        overlay.presence = Presence::Shown { occluded: false };
        overlay.rt.window_focus(true);
        overlay.hide();
        assert_eq!(overlay.rt.state, [true, false], "{keys:?}");
        assert_eq!(overlay.rt.shell_request, None, "{keys:?}: immediate hide discards its own blur's Shell::Close");
        assert!(!overlay.presence.shown(), "{keys:?}");

        // Fading hide while focused (macOS/Windows keep drawing through the fade, so hidden_input
        // does not run): Shell::Close must still be cleared so the subsequent native blur does not
        // abort the fade-out or hide the overlay twice.
        overlay.presence = Presence::Shown { occluded: false };
        overlay.rt.window_focus(true);
        overlay.hide_fading(std::time::Duration::from_millis(150));
        assert_eq!(overlay.rt.state, [true, false, true, false], "{keys:?}");
        assert_eq!(overlay.rt.shell_request, None, "{keys:?}: fade-out hide discards its own blur's Shell::Close");
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            assert!(overlay.presence.fading(), "{keys:?}: blur close request must not abort the fade-out");
        }
        // Native Focused(false) arriving after hide (macOS ResignKey / Windows SW_HIDE).
        overlay.rt.window_focus(false);
        assert_eq!(overlay.rt.state, [true, false, true, false], "{keys:?}: native blur after hide is deduplicated");
        assert_eq!(overlay.rt.shell_request, None, "{keys:?}");

        // Blur-first path (clicking outside): on_focus(false) queues Shell::Close, host takes it
        // and calls hide(), and hide_window does not fire a second blur.
        overlay.presence = Presence::Shown { occluded: false };
        overlay.rt.window_focus(true);
        overlay.rt.window_focus(false);
        assert_eq!(overlay.rt.shell_request.take(), Some(crate::el::Shell::Close), "{keys:?}");
        overlay.hide();
        assert_eq!(overlay.rt.state, [true, false, true, false, true, false], "{keys:?}");
        assert_eq!(overlay.rt.shell_request, None, "{keys:?}");
    }
}

/// Native platforms (macOS, Windows) still deliver `WindowEvent::Focused(false)` when the panel or
/// window hides. Both `OverlaySpec::on_focus` and `El::on_window_focus` must hear each edge
/// exactly once across show -> hide -> native blur -> show.
#[test]
fn native_blur_after_hide_does_not_double_report_focus_loss() {
    #[derive(Default)]
    struct Seen { callback: Vec<bool>, element: Vec<bool> }
    fn focus_view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().size(20.0, 20.0).on_window_focus(|s: &mut Seen, focused, _| s.element.push(focused))
    }
    let app = AppSpec::new("focus", (40.0, 20.0), Seen::default, focus_view);
    let spec = OverlaySpec::new("focus", app.size, focus_view)
        .options(OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() })
        .on_focus(|s: &mut Seen, focused, _| s.callback.push(focused));
    let (mut overlay, _) = Overlay::new(spec, Seen::default(), &app);
    overlay.rt.frame(0.0);

    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.window_focus(true);
    overlay.advance();
    overlay.hide();
    // Native WindowEvent::Focused(false) after hide_window (macOS ResignKey / Windows SW_HIDE).
    overlay.rt.window_focus(false);
    overlay.hidden_input();
    // Next show regains focus.
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.window_focus(true);
    overlay.advance();

    assert_eq!(overlay.rt.state.callback, [true, false, true]);
    assert_eq!(overlay.rt.state.element, [true, false, true]);
}

#[test]
fn a_focused_field_in_a_hiding_overlay_fires_on_focus_lost_once() {
    #[derive(Default)]
    struct S { edit: crate::TextEdit, saved: Vec<String> }
    fn field_view(s: &S, _: &mut Cx<S>) -> El {
        crate::col().size(200.0, 60.0).child(
            crate::text_input(&s.edit, crate::TextStyle::new(14.0, 400.0))
                .key("field")
                .size(180.0, 28.0)
                .on_edit(|s: &mut S| &mut s.edit)
                .on_focus_lost(|s: &mut S, _| s.saved.push(s.edit.text.clone())),
        )
    }
    let app = AppSpec::new("palette", (200.0, 60.0), S::default, field_view);
    let spec = OverlaySpec::new("palette", app.size, field_view)
        .options(OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, S::default(), &app);
    overlay.rt.frame(0.0);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.window_focus(true);
    overlay.rt.update(|s, _| s.edit.focused = true);
    overlay.rt.frame(0.0);
    overlay.rt.key(crate::KeyEvent { key: crate::Key::Text("query".into()), mods: crate::Mods::default() });
    overlay.rt.frame(0.0);

    overlay.hide();
    // Native blur arriving after hide must not fire a second blur.
    overlay.rt.window_focus(false);
    overlay.hidden_input();
    assert_eq!(overlay.rt.state.saved, ["query"]);
}

fn sample_high_contrast() -> crate::SystemContrast {
    crate::SystemContrast {
        window: crate::Color::BLACK,
        text: crate::Color::WHITE,
        highlight: crate::Color { r: 0.2, g: 0.7, b: 0.9, a: 1.0 },
        highlight_text: crate::Color::BLACK,
        disabled: crate::Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 },
        button: crate::Color::BLACK,
        button_text: crate::Color::WHITE,
        link: crate::Color { r: 0.4, g: 0.8, b: 1.0, a: 1.0 },
    }
}

/// A non-activating overlay (`KeyPolicy::None`) never receives `WindowEvent::Focused`, so it must
/// reflect an existing high-contrast preference on its first draw without waiting for a
/// settings-change notification; when no contrast preference is active, defaults remain off.
#[test]
fn non_activating_overlay_sees_existing_high_contrast_on_first_draw() {
    use std::cell::RefCell;
    use std::rc::Rc;

    type Seen = Rc<RefCell<Vec<(Option<crate::SystemContrast>, bool)>>>;
    fn contrast_view(seen: &Seen, cx: &mut Cx<Seen>) -> El {
        seen.borrow_mut().push((cx.system_contrast(), cx.system_increased_contrast()));
        el().size(40.0, 20.0)
    }

    let hc = sample_high_contrast();
    {
        let _guard = crate::platform::preferences::test_overrides::set_contrast(Some(hc), true);
        let seen: Seen = Rc::default();
        let app = AppSpec::new("hc-overlay", (40.0, 20.0), Seen::default, contrast_view);
        let spec = OverlaySpec::new("hc-overlay", app.size, contrast_view)
            .options(OverlayOptions { keys: KeyPolicy::None, ..Default::default() });
        let (mut overlay, _) = Overlay::new(spec, seen.clone(), &app);
        // First draw without any focus event or settings-change notification.
        overlay.rt.frame(0.0);
        assert_eq!(seen.borrow().as_slice(), &[(Some(hc), true)]);
        assert_eq!(overlay.rt.core().system_contrast(), Some(hc));
    }
    {
        let _guard = crate::platform::preferences::test_overrides::set_contrast(None, false);
        let seen: Seen = Rc::default();
        let app = AppSpec::new("plain-overlay", (40.0, 20.0), Seen::default, contrast_view);
        let spec = OverlaySpec::new("plain-overlay", app.size, contrast_view)
            .options(OverlayOptions { keys: KeyPolicy::None, ..Default::default() });
        let (mut overlay, _) = Overlay::new(spec, seen.clone(), &app);
        overlay.rt.frame(0.0);
        assert_eq!(seen.borrow().as_slice(), &[(None, false)]);
        assert_eq!(overlay.rt.core().system_contrast(), None);
    }
}

/// An overlay created or parked while hidden misses `WM_SETTINGCHANGE`; revealing it refreshes
/// contrast preferences before its first visible draw and marks retained surfaces dirty.
#[test]
fn hidden_non_activating_overlay_picks_up_high_contrast_before_show() {
    use std::cell::RefCell;
    use std::rc::Rc;

    type Seen = Rc<RefCell<Vec<(Option<crate::SystemContrast>, bool)>>>;
    fn contrast_view(seen: &Seen, cx: &mut Cx<Seen>) -> El {
        seen.borrow_mut().push((cx.system_contrast(), cx.system_increased_contrast()));
        el().size(40.0, 20.0)
    }

    let hc = sample_high_contrast();
    let seen: Seen = Rc::default();
    let app = AppSpec::new("hidden-hc", (40.0, 20.0), Seen::default, contrast_view);
    let spec = OverlaySpec::new("hidden-hc", app.size, contrast_view)
        .options(OverlayOptions { keys: KeyPolicy::None, ..Default::default() });

    let mut overlay = {
        let _off = crate::platform::preferences::test_overrides::set_contrast(None, false);
        let (mut overlay, _) = Overlay::new(spec, seen.clone(), &app);
        overlay.rt.frame(0.0);
        overlay
    };
    assert_eq!(seen.borrow().as_slice(), &[(None, false)]);
    overlay.dirty = false;

    // High contrast turns on while the overlay is hidden (no HWND / no focus event).
    {
        let _on = crate::platform::preferences::test_overrides::set_contrast(Some(hc), true);
        overlay.core.refresh_preferences_for_show(overlay.rt.core_mut());
        assert!(overlay.dirty, "contrast change before show must mark the overlay dirty");
        overlay.rt.frame(0.0);
    }
    assert_eq!(seen.borrow().as_slice(), &[(None, false), (Some(hc), true)]);
    overlay.dirty = false;

    // High contrast turns back off while hidden.
    {
        let _off = crate::platform::preferences::test_overrides::set_contrast(None, false);
        overlay.core.refresh_preferences_for_show(overlay.rt.core_mut());
        assert!(overlay.dirty, "clearing contrast before show must mark the overlay dirty");
        overlay.rt.frame(0.0);
    }
    assert_eq!(seen.borrow().as_slice(), &[(None, false), (Some(hc), true), (None, false)]);
}

/// Non-activating overlays sample Reduce Transparency at creation and refresh it before reveal.
#[test]
fn non_activating_overlay_tracks_reduced_transparency_on_create_and_before_show() {
    use std::cell::RefCell;
    use std::rc::Rc;

    type Seen = Rc<RefCell<Vec<bool>>>;
    fn view(seen: &Seen, cx: &mut Cx<Seen>) -> El {
        seen.borrow_mut().push(cx.system_reduced_transparency());
        el().size(40.0, 20.0)
    }

    let seen: Seen = Rc::default();
    let app = AppSpec::new("rt-overlay", (40.0, 20.0), Seen::default, view);
    let spec = OverlaySpec::new("rt-overlay", app.size, view)
        .options(OverlayOptions { keys: KeyPolicy::None, ..Default::default() });
    let mut overlay = {
        let _on = crate::platform::preferences::test_overrides::set_reduced_transparency(true);
        let (mut overlay, _) = Overlay::new(spec, seen.clone(), &app);
        overlay.rt.frame(0.0);
        overlay
    };
    assert_eq!(seen.borrow().as_slice(), &[true]);
    overlay.dirty = false;

    {
        let _off = crate::platform::preferences::test_overrides::set_reduced_transparency(false);
        overlay.core.refresh_preferences_for_show(overlay.rt.core_mut());
        assert!(overlay.dirty, "reduced transparency change before show must mark overlay dirty");
        overlay.rt.frame(0.0);
    }
    assert_eq!(seen.borrow().as_slice(), &[true, false]);
}

const BLINK_CARET_COLOR: crate::Color = crate::Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLINK_SEL_COLOR: crate::Color = crate::Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 };

struct BlinkOverlayState {
    edit: crate::TextEdit,
    blink: bool,
}

impl BlinkOverlayState {
    fn focused(text: &str) -> Self {
        let mut edit = crate::TextEdit::new(text);
        edit.focused = true;
        Self { edit, blink: true }
    }
}

fn blink_overlay_view(s: &BlinkOverlayState, _: &mut Cx<BlinkOverlayState>) -> El {
    crate::text_input(&s.edit, crate::TextStyle::new(14.0, 400.0))
        .key("field")
        .label("field")
        .size(200.0, 40.0)
        .caret(BLINK_CARET_COLOR, BLINK_SEL_COLOR)
        .caret_blink(s.blink)
        .on_edit(|s: &mut BlinkOverlayState| &mut s.edit)
}

fn count_blink_caret_quads(rt: &crate::Runtime<BlinkOverlayState>) -> usize {
    let want = [BLINK_CARET_COLOR.r, BLINK_CARET_COLOR.g, BLINK_CARET_COLOR.b, BLINK_CARET_COLOR.a];
    rt.instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.02))
        .count()
}

/// A shown `KeyPolicy::None` non-activating overlay never takes OS window focus (`window_focused`
/// stays `None` or `Some(false)`), yet a focused `text_input` inside it must blink at the
/// platform rate while visible, reset on external state updates (e.g. a key tap), and stop waking
/// when hidden, occluded, idle-timed-out, or opted out.
#[test]
fn non_activating_overlay_caret_blinks_while_shown_and_stops_when_hidden() {
    let app = AppSpec::new("blink-hud", (200.0, 40.0), || BlinkOverlayState::focused("hi"), blink_overlay_view);
    let spec = OverlaySpec::new("blink-hud", app.size, blink_overlay_view)
        .options(OverlayOptions { keys: KeyPolicy::None, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, BlinkOverlayState::focused("hi"), &app);
    let wall_start = overlay.rt.wall_start;
    overlay.rt.wall_start = None;
    overlay.rt.set_system_reduced_motion(false);
    overlay.rt.set_system_caret_blink(Some((0.5, 0.5)));

    // 1. Hidden / prewarmed before reveal (`live_visible == false`): solid caret, zero wakes.
    overlay.rt.frame(0.0);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "prewarmed overlay still paints caret");
    assert_eq!(overlay.rt.wake_deadline(), None, "hidden KeyPolicy::None overlay schedules zero blink wakes");
    overlay.rt.wall_start = wall_start;
    assert_eq!(overlay.wake_deadline(), None);
    overlay.rt.wall_start = None;

    // 2. Shown without any OS window focus event (`window_focused == None`): blinks render-side
    //    with zero view commits and publishes a wake deadline to the overlay host.
    overlay.presence = Presence::Shown { occluded: false };
    overlay.resume_live();
    overlay.rt.frame(0.0);
    let commits_at_show = overlay.rt.stats.commits;
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "caret starts visible on show");
    assert!((overlay.rt.wake_deadline().expect("blink wake armed") - 0.5).abs() < 1e-6);
    overlay.rt.wall_start = wall_start;
    assert!(overlay.wake_deadline().is_some(), "overlay host observes the blink wake deadline");
    overlay.rt.wall_start = None;
    assert!(!overlay.rt.animating, "caret blink uses discrete wakes, not continuous animation");

    overlay.rt.frame(0.5);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 0, "caret hides after on_period");
    assert!((overlay.rt.wake_deadline().expect("next wake armed") - 1.0).abs() < 1e-6);
    assert_eq!(overlay.rt.stats.commits, commits_at_show, "blink toggle must not re-run the view");

    overlay.rt.frame(0.5);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "caret reappears after off_period");
    assert!((overlay.rt.wake_deadline().expect("next wake armed") - 1.5).abs() < 1e-6);
    assert_eq!(overlay.rt.stats.commits, commits_at_show, "blink cycle must not re-run the view");

    // 3. A spurious `WindowEvent::Focused(false)` on a `KeyPolicy::None` overlay must neither
    //    hide the caret nor stop blinking.
    overlay.rt.window_focus(false);
    overlay.rt.frame(0.0);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "KeyPolicy::None keeps caret when window_focused is Some(false)");
    assert!(overlay.rt.wake_deadline().is_some());
    overlay.rt.frame(0.5);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 0, "KeyPolicy::None still blinks off when window_focused is Some(false)");

    // 4. External key-tap/hook edit while hidden immediately restores the caret for a full on period.
    overlay.rt.update(|s, _| {
        s.edit.text.push('!');
        s.edit.focus = s.edit.text.len();
        s.edit.anchor = s.edit.focus;
    });
    overlay.rt.frame(0.0);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "external edit resets hidden caret to visible");
    assert!((overlay.rt.wake_deadline().expect("wake reset") - (overlay.rt.clock + 0.5)).abs() < 1e-6);

    // 5. Losing live visibility (occlusion / hide) clears wakes immediately; resuming restarts from visible.
    overlay.rt.frame(0.5);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 0);
    overlay.rt.set_live_visible(false);
    assert_eq!(overlay.rt.wake_deadline(), None, "occluded/hidden overlay clears blink wakes");
    overlay.resume_live();
    overlay.rt.frame(0.1);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "resumed overlay restarts caret visible");
    assert!((overlay.rt.wake_deadline().expect("wake re-armed") - (overlay.rt.clock + 0.5)).abs() < 1e-6);

    // 6. Idle cutoff rests solid; hiding and re-showing restarts a fresh blink cycle.
    overlay.rt.frame(60.0);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "rests solid after 60 s idle");
    assert_eq!(overlay.rt.wake_deadline(), None, "zero wakes once resting");
    overlay.hide();
    overlay.presence = Presence::Shown { occluded: false };
    overlay.resume_live();
    overlay.rt.frame(0.0);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1);
    assert!((overlay.rt.wake_deadline().expect("show restarts blink") - (overlay.rt.clock + 0.5)).abs() < 1e-6);

    // 7. OS blink disabled and El::caret_blink(false) opt-out keep caret solid with zero wakes.
    overlay.rt.set_system_caret_blink(None);
    overlay.rt.frame(0.5);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1);
    assert_eq!(overlay.rt.wake_deadline(), None, "OS blink disabled schedules zero wakes");
    overlay.rt.set_system_caret_blink(Some((0.5, 0.5)));
    overlay.rt.frame(0.0);
    assert!(overlay.rt.wake_deadline().is_some());

    overlay.rt.update(|s, _| s.blink = false);
    overlay.rt.frame(0.5);
    assert_eq!(count_blink_caret_quads(&overlay.rt), 1);
    assert_eq!(overlay.rt.wake_deadline(), None, "El::caret_blink(false) schedules zero wakes");
}

/// Key-taking overlays (`KeyPolicy::OnDemand` and `KeyPolicy::Exclusive`) continue gating caret
/// blinking on native window focus (`window_focused == Some(true)`).
#[test]
fn key_taking_overlays_still_gate_caret_blink_on_window_focus() {
    for keys in [KeyPolicy::OnDemand, KeyPolicy::Exclusive] {
        let app = AppSpec::new("picker", (200.0, 40.0), || BlinkOverlayState::focused("hi"), blink_overlay_view);
        let spec = OverlaySpec::new("picker", app.size, blink_overlay_view)
            .options(OverlayOptions { keys, ..Default::default() });
        let (mut overlay, _) = Overlay::new(spec, BlinkOverlayState::focused("hi"), &app);
        overlay.rt.wall_start = None;
        overlay.rt.set_system_reduced_motion(false);
        overlay.rt.set_system_caret_blink(Some((0.5, 0.5)));
        overlay.presence = Presence::Shown { occluded: false };
        overlay.resume_live();

        // Unfocused (`window_focused == None`): solid caret, zero blink wakes.
        overlay.rt.frame(0.0);
        assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "{keys:?}: solid before focus");
        assert_eq!(overlay.rt.wake_deadline(), None, "{keys:?}: zero blink wakes before window_focus(true)");
        overlay.rt.frame(0.5);
        assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "{keys:?}: stays solid without focus");

        // Focused (`window_focused == Some(true)`): blinks normally.
        overlay.rt.window_focus(true);
        overlay.rt.frame(0.0);
        assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "{keys:?}: visible on focus");
        assert!(overlay.rt.wake_deadline().is_some(), "{keys:?}: blink wake armed on focus");
        overlay.rt.frame(0.5);
        assert_eq!(count_blink_caret_quads(&overlay.rt), 0, "{keys:?}: blinks off when focused");
        overlay.rt.frame(0.5);
        assert_eq!(count_blink_caret_quads(&overlay.rt), 1, "{keys:?}: blinks back on when focused");

        // Blurred (`window_focused == Some(false)`): hides caret, zero wakes.
        overlay.rt.window_focus(false);
        overlay.rt.frame(0.0);
        assert_eq!(count_blink_caret_quads(&overlay.rt), 0, "{keys:?}: blurred overlay hides caret");
        assert_eq!(overlay.rt.wake_deadline(), None, "{keys:?}: blurred overlay schedules zero wakes");
    }
}

/// Overlay accessibility turns re-sample `system_screen_reader` only when shown and after the
/// overlay's own accessibility adapter waker (or initial attach latch) fired, never while hidden
/// or on idle turns.
#[test]
fn overlay_a11y_screen_reader_probes_only_when_shown_and_woken() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use super::super::OverlayCore;

    fn reader_view(_: &(), cx: &mut Cx<()>) -> El {
        let _ = cx.system_screen_reader();
        el().size(20.0, 20.0)
    }
    fn plain_view(_: &(), _: &mut Cx<()>) -> El { el().size(20.0, 20.0) }

    let app = AppSpec::new("sr-ov", (20.0, 20.0), || (), reader_view);
    let (mut reader, _) = Overlay::new(OverlaySpec::new("sr-ov", app.size, reader_view), (), &app);
    reader.rt.set_system_screen_reader(false);
    reader.rt.frame(0.0);

    let probes = AtomicUsize::new(0);
    let os_sr = AtomicBool::new(true);
    let probe = || {
        probes.fetch_add(1, Ordering::Relaxed);
        os_sr.load(Ordering::Relaxed)
    };

    // No adapter latch yet: never probes, hidden or shown.
    assert!(!OverlayCore::refresh_screen_reader_if_woken(false, reader.core.a11y_woken.as_deref(), reader.rt.core_mut(), probe));
    assert!(!OverlayCore::refresh_screen_reader_if_woken(true, reader.core.a11y_woken.as_deref(), reader.rt.core_mut(), probe));
    assert_eq!(probes.load(Ordering::Relaxed), 0);

    // Attach starts latched once, but hidden turns still skip probing until shown.
    let base_wakes = Arc::new(AtomicUsize::new(0));
    let bw = Arc::clone(&base_wakes);
    let a11y_wake = reader.core.wrap_a11y_wake(Arc::new(move || { bw.fetch_add(1, Ordering::Relaxed); }));
    assert!(!OverlayCore::refresh_screen_reader_if_woken(false, reader.core.a11y_woken.as_deref(), reader.rt.core_mut(), probe));
    assert_eq!(probes.load(Ordering::Relaxed), 0);

    // First shown turn after attach consumes the latch and wakes the reading overlay on flip.
    assert!(OverlayCore::refresh_screen_reader_if_woken(true, reader.core.a11y_woken.as_deref(), reader.rt.core_mut(), probe));
    assert_eq!(probes.load(Ordering::Relaxed), 1);
    assert!(reader.rt.system_screen_reader());

    // Subsequent idle turns while shown never probe until the adapter waker fires again.
    os_sr.store(false, Ordering::Relaxed);
    assert!(!OverlayCore::refresh_screen_reader_if_woken(true, reader.core.a11y_woken.as_deref(), reader.rt.core_mut(), probe));
    assert_eq!(probes.load(Ordering::Relaxed), 1);

    // Firing the wrapped waker forwards to the base waker and enables one probe.
    a11y_wake();
    assert_eq!(base_wakes.load(Ordering::Relaxed), 1);
    assert!(OverlayCore::refresh_screen_reader_if_woken(true, reader.core.a11y_woken.as_deref(), reader.rt.core_mut(), probe));
    assert_eq!(probes.load(Ordering::Relaxed), 2);
    assert!(!reader.rt.system_screen_reader());

    // Re-attaching isolates the new latch from a stale waker, and refresh_preferences_for_show clears it.
    let new_wake = reader.core.wrap_a11y_wake(Arc::new(|| {}));
    reader.core.refresh_preferences_for_show(reader.rt.core_mut());
    a11y_wake();
    assert!(!OverlayCore::refresh_screen_reader_if_woken(true, reader.core.a11y_woken.as_deref(), reader.rt.core_mut(), probe));
    assert_eq!(probes.load(Ordering::Relaxed), 2);

    // A wake with no value change probes once and does not queue a redraw.
    os_sr.store(reader.rt.system_screen_reader(), Ordering::Relaxed);
    new_wake();
    assert!(!OverlayCore::refresh_screen_reader_if_woken(true, reader.core.a11y_woken.as_deref(), reader.rt.core_mut(), probe));
    assert_eq!(probes.load(Ordering::Relaxed), 3);

    // Non-reading overlay updates cached state on wake without marking dirty or queueing a redraw.
    let (mut plain, _) = Overlay::new(OverlaySpec::new("plain-ov", app.size, plain_view), (), &app);
    plain.rt.set_system_screen_reader(false);
    plain.rt.frame(0.0);
    let _plain_wake = plain.core.wrap_a11y_wake(Arc::new(|| {}));
    os_sr.store(true, Ordering::Relaxed);
    assert!(!OverlayCore::refresh_screen_reader_if_woken(true, plain.core.a11y_woken.as_deref(), plain.rt.core_mut(), probe));
    assert_eq!(probes.load(Ordering::Relaxed), 4);
    assert!(plain.rt.system_screen_reader());
    assert!(!plain.rt.core().stale());
}

#[test]
fn overlay_a11y_focus_tracks_window_focus_reattach_and_hide() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use crate::overlay::OverlayA11yEvent;
    use crate::{KeyPolicy, OverlayOptions};

    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(120.0, 40.0) }

    let app = AppSpec::new("a11y-focus-ov", (120.0, 40.0), || (), view);
    let spec = OverlaySpec::new("a11y-focus-ov", app.size, view)
        .options(OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, (), &app);
    let log = Rc::new(RefCell::new(Vec::new()));
    overlay.core.a11y_test_log = Some(Rc::clone(&log));
    overlay.core.presence = Presence::Shown { occluded: false };
    overlay.rt.frame(0.0);

    let take = || std::mem::take(&mut *log.borrow_mut());

    // Initial unfocused turn seeds `Focus(false)` before syncing the tree.
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Focus(false), OverlayA11yEvent::Sync]);

    // Steady turn does not repeat focus notifications.
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync]);

    // Focus gain is forwarded strictly after syncing the tree.
    overlay.apply_window_focus(true);
    assert!(take().is_empty());
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync, OverlayA11yEvent::Focus(true)]);

    // Recreating the surface while holding keyboard focus re-seeds the new adapter.
    overlay.core.reset_a11y_focus();
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync, OverlayA11yEvent::Focus(true)]);

    // Blur notifies the adapter immediately, before the next tree sync, with no duplicate.
    overlay.apply_window_focus(false);
    assert_eq!(take(), [OverlayA11yEvent::Focus(false)]);
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync]);

    // A focus loss discovered directly in `a11y_turn` is still sent before syncing.
    overlay.apply_window_focus(true);
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync, OverlayA11yEvent::Focus(true)]);
    overlay.rt.window_focus(false);
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Focus(false), OverlayA11yEvent::Sync]);

    // Hiding a focused overlay clears adapter focus immediately, and stays unfocused while hidden.
    overlay.apply_window_focus(true);
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync, OverlayA11yEvent::Focus(true)]);
    overlay.hide();
    assert_eq!(take(), [OverlayA11yEvent::Focus(false)]);
    overlay.apply_window_focus(true);
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync]);
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[test]
fn overlay_a11y_focus_tracks_layer_surface_input_and_hide() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use crate::overlay::OverlayA11yEvent;
    use crate::platform::layer_shell::Input;
    use crate::{KeyPolicy, OverlayOptions};

    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(120.0, 40.0) }

    let app = AppSpec::new("a11y-layer-ov", (120.0, 40.0), || (), view);
    let spec = OverlaySpec::new("a11y-layer-ov", app.size, view)
        .options(OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, (), &app);
    let log = Rc::new(RefCell::new(Vec::new()));
    overlay.core.a11y_test_log = Some(Rc::clone(&log));
    overlay.core.presence = Presence::Shown { occluded: false };
    overlay.rt.frame(0.0);

    let take = || std::mem::take(&mut *log.borrow_mut());

    // Layer-shell / session-lock keyboard enter forwards focus gain after syncing.
    overlay.surface_input(Input::Focus(true));
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync, OverlayA11yEvent::Focus(true)]);

    // Keyboard leave clears adapter focus immediately before the next sync.
    overlay.surface_input(Input::Focus(false));
    assert_eq!(take(), [OverlayA11yEvent::Focus(false)]);
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync]);

    // Hiding while focused clears adapter focus before the Wayland surface is dropped.
    overlay.surface_input(Input::Focus(true));
    overlay.core.a11y_turn(overlay.rt.core_mut());
    assert_eq!(take(), [OverlayA11yEvent::Sync, OverlayA11yEvent::Focus(true)]);
    overlay.hide();
    assert_eq!(take(), [OverlayA11yEvent::Focus(false)]);
}
