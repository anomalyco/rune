use super::defers_input_wake;
use super::keys::note_ime_pacing;
use crate::input::host_events::{ImeOutcome, ImeSync, ime_event_core, ime_sync_step};
use crate::window::surface::{LoopFrame, TimerFrame};
use crate::{Cx, El, Env, Ime, Runtime, TextEdit, TextStyle, el, text_input};

struct FieldState {
    field: TextEdit,
}

fn field_view(s: &FieldState, _: &mut Cx<FieldState>) -> El {
    text_input(&s.field, TextStyle::new(14.0, 400.0))
        .key("field")
        .label("Field")
        .size(200.0, 32.0)
        .on_edit(|s: &mut FieldState| &mut s.field)
}

fn focused_field_runtime() -> (Runtime<FieldState>, ImeSync) {
    let mut field = TextEdit::default();
    field.focused = true;
    let mut rt = Runtime::new(FieldState { field }, field_view, (240.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(step.set_allowed, Some(true));
    assert!(step.cursor_area.is_some());
    (rt, ime)
}

#[derive(Default)]
struct AppImeState {
    heard: Vec<Ime>,
}

fn app_ime_view(_: &AppImeState, _: &mut Cx<AppImeState>) -> El {
    el().key("editor").ime_cursor().size(200.0, 32.0)
}

fn app_ime_runtime() -> (Runtime<AppImeState>, ImeSync) {
    let mut rt = Runtime::new(AppImeState::default(), app_ime_view, (240.0, 80.0), Env::new(true, 1.0));
    rt.hooks.on_ime = Some(|s, ev, _| {
        s.heard.push(ev.clone());
        true
    });
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    let step = ime_sync_step(rt.core_mut(), &mut ime, true);
    assert_eq!(step.set_allowed, Some(true));
    (rt, ime)
}

fn dispatch_ime<S: 'static>(
    rt: &mut Runtime<S>,
    ime: &mut ImeSync,
    event: Ime,
    now: crate::time::Instant,
) -> (ImeOutcome, bool, bool) {
    let mut timer = TimerFrame::default();
    timer.asked_quiet(now);
    let mut loops = LoopFrame::default();
    let has_on_ime = rt.hooks.on_ime.is_some();
    let outcome = ime_event_core(rt.core_mut(), has_on_ime, ime, None, event);
    let woke = note_ime_pacing(&mut timer, &mut loops, outcome);
    assert_eq!(woke, outcome.redraw);
    let stayed_quiet = timer.take_quiet();
    let untouched = loops.only_loops();
    (outcome, stayed_quiet, untouched)
}

#[test]
fn window_event_defers_wake_for_ime_and_cursor_moved_only() {
    use winit::dpi::PhysicalPosition;
    use winit::event::{DeviceId, Ime as WinitIme, WindowEvent};

    let device = DeviceId::dummy();
    assert!(defers_input_wake(&WindowEvent::Ime(WinitIme::Enabled)));
    assert!(defers_input_wake(&WindowEvent::Ime(WinitIme::Disabled)));
    assert!(defers_input_wake(&WindowEvent::Ime(WinitIme::Preedit(String::new(), None))));
    assert!(defers_input_wake(&WindowEvent::Ime(WinitIme::Preedit("ni".into(), Some((2, 2))))));
    assert!(defers_input_wake(&WindowEvent::Ime(WinitIme::Commit(String::new()))));
    assert!(defers_input_wake(&WindowEvent::Ime(WinitIme::Commit("你".into()))));
    assert!(defers_input_wake(&WindowEvent::CursorMoved {
        device_id: device,
        position: PhysicalPosition::new(12.0, 18.0),
    }));
    assert!(!defers_input_wake(&WindowEvent::Focused(true)));
    assert!(!defers_input_wake(&WindowEvent::RedrawRequested));
    assert!(!defers_input_wake(&WindowEvent::CursorLeft { device_id: device }));
}

#[test]
fn idle_empty_preedit_and_commit_repeats_do_not_redraw_or_break_quiet() {
    let now = crate::time::now();
    let (mut rt, mut ime) = focused_field_runtime();

    for _ in 0..8 {
        let (outcome, quiet, untouched) = dispatch_ime(
            &mut rt,
            &mut ime,
            Ime::Preedit(String::new(), None, Vec::new()),
            now,
        );
        assert_eq!(outcome, ImeOutcome { redraw: false, sync_area: false });
        assert!(quiet, "idle empty Preedit must leave TimerFrame quiet");
        assert!(untouched, "idle empty Preedit must leave LoopFrame untouched");
        assert!(!rt.core().stale(), "idle empty Preedit must not mark runtime stale");
        assert!(!rt.core().has_input_waiting(), "idle empty Preedit must not queue Action::Ime");
    }

    for _ in 0..4 {
        let (outcome, quiet, untouched) = dispatch_ime(
            &mut rt,
            &mut ime,
            Ime::Commit(String::new()),
            now,
        );
        assert_eq!(outcome, ImeOutcome { redraw: false, sync_area: false });
        assert!(quiet, "idle empty Commit must leave TimerFrame quiet");
        assert!(untouched, "idle empty Commit must leave LoopFrame untouched");
        assert!(!rt.core().stale());
        assert!(!rt.core().has_input_waiting());
    }
}

#[test]
fn active_preedit_cursor_move_cancel_and_commit_all_redraw_then_rest() {
    let now = crate::time::now();
    let (mut rt, mut ime) = focused_field_runtime();

    // Start composition.
    let (outcome, quiet, untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()),
        now,
    );
    assert_eq!(outcome, ImeOutcome { redraw: true, sync_area: false });
    assert!(!quiet && !untouched);
    rt.frame(0.0);
    assert_eq!(rt.state.field.preedit(), Some(("ni", Some((2, 2)))));

    // Move cursor inside active non-empty preedit.
    let (outcome, quiet, untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit("ni".into(), Some((0, 2)), Vec::new()),
        now,
    );
    assert_eq!(outcome, ImeOutcome { redraw: true, sync_area: false });
    assert!(!quiet && !untouched);
    rt.frame(0.0);
    assert_eq!(rt.state.field.preedit(), Some(("ni", Some((0, 2)))));

    // Cancel active preedit ("ni" -> "") must redraw and wake.
    let (outcome, quiet, untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit(String::new(), None, Vec::new()),
        now,
    );
    assert_eq!(outcome, ImeOutcome { redraw: true, sync_area: false });
    assert!(!quiet && !untouched);

    // Immediate duplicate empty preedit in the same turn stays quiet.
    let (dup, dup_quiet, dup_untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit(String::new(), None, Vec::new()),
        now,
    );
    assert_eq!(dup, ImeOutcome { redraw: false, sync_area: false });
    assert!(dup_quiet && dup_untouched);

    rt.frame(0.0);
    assert_eq!(rt.state.field.preedit(), None);

    // Idle empty repeat after cancel stays quiet.
    let (idle, idle_quiet, idle_untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit(String::new(), None, Vec::new()),
        now,
    );
    assert_eq!(idle, ImeOutcome { redraw: false, sync_area: false });
    assert!(idle_quiet && idle_untouched);
    assert!(!rt.core().stale());

    // Non-empty Commit redraws and inserts text; trailing empty Preedit stays quiet.
    let (commit, c_quiet, c_untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Commit("你".into()),
        now,
    );
    assert_eq!(commit, ImeOutcome { redraw: true, sync_area: false });
    assert!(!c_quiet && !c_untouched);
    rt.frame(0.0);
    assert_eq!(rt.state.field.text, "你");

    let (trail, t_quiet, t_untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit(String::new(), None, Vec::new()),
        now,
    );
    assert_eq!(trail, ImeOutcome { redraw: false, sync_area: false });
    assert!(t_quiet && t_untouched);

    // Empty Commit while a composition IS active ends it and redraws.
    let (open, _, _) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit("hao".into(), Some((3, 3)), Vec::new()),
        now,
    );
    assert!(open.redraw);
    rt.frame(0.0);
    let (clear_commit, cc_quiet, cc_untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Commit(String::new()),
        now,
    );
    assert_eq!(clear_commit, ImeOutcome { redraw: true, sync_area: false });
    assert!(!cc_quiet && !cc_untouched);
    rt.frame(0.0);
    assert_eq!(rt.state.field.preedit(), None);
    assert_eq!(rt.state.field.text, "你");
}

#[test]
fn enabled_and_disabled_without_on_ime_never_redraw_and_sync_area_only_on_transition() {
    let now = crate::time::now();
    let (mut rt, mut ime) = focused_field_runtime();

    // Steady initial Disabled stays quiet without invalidating cursor area.
    let (d0, q0, u0) = dispatch_ime(&mut rt, &mut ime, Ime::Disabled, now);
    assert_eq!(d0, ImeOutcome { redraw: false, sync_area: false });
    assert!(q0 && u0);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).cursor_area, None);

    // Disabled -> Enabled invalidates cached area and asks host to sync_area without redrawing.
    let (e1, q1, u1) = dispatch_ime(&mut rt, &mut ime, Ime::Enabled, now);
    assert_eq!(e1, ImeOutcome { redraw: false, sync_area: true });
    assert!(q1 && u1);
    assert!(!rt.core().stale());
    assert!(ime_sync_step(rt.core_mut(), &mut ime, true).cursor_area.is_some());

    // Steady Enabled repeat stays quiet and does NOT ask to resend cursor area.
    let (e2, q2, u2) = dispatch_ime(&mut rt, &mut ime, Ime::Enabled, now);
    assert_eq!(e2, ImeOutcome { redraw: false, sync_area: false });
    assert!(q2 && u2);
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).cursor_area, None);

    // Enabled -> Disabled stays quiet (no App::on_ime and no active composition).
    let (d1, q3, u3) = dispatch_ime(&mut rt, &mut ime, Ime::Disabled, now);
    assert_eq!(d1, ImeOutcome { redraw: false, sync_area: false });
    assert!(q3 && u3);

    // Steady Disabled repeat stays quiet.
    let (d2, q4, u4) = dispatch_ime(&mut rt, &mut ime, Ime::Disabled, now);
    assert_eq!(d2, ImeOutcome { redraw: false, sync_area: false });
    assert!(q4 && u4);

    // Clearing host IME state (blur / window recreate) re-arms Disabled -> Enabled area sync.
    let (e3, _, _) = dispatch_ime(&mut rt, &mut ime, Ime::Enabled, now);
    assert_eq!(e3, ImeOutcome { redraw: false, sync_area: true });
    ime.clear();
    assert_eq!(ime_sync_step(rt.core_mut(), &mut ime, true).set_allowed, Some(true));
    let (d_blur, q_blur, u_blur) = dispatch_ime(&mut rt, &mut ime, Ime::Disabled, now);
    assert_eq!(d_blur, ImeOutcome { redraw: false, sync_area: false });
    assert!(q_blur && u_blur);
    let (e_refocus, q_ref, u_ref) = dispatch_ime(&mut rt, &mut ime, Ime::Enabled, now);
    assert_eq!(e_refocus, ImeOutcome { redraw: false, sync_area: true });
    assert!(q_ref && u_ref);
}

#[test]
fn app_on_ime_delivers_transitions_and_suppresses_steady_repeats() {
    let now = crate::time::now();
    let (mut rt, mut ime) = app_ime_runtime();

    // Idle empty Preedit and Commit stay quiet even when App::on_ime is registered.
    let (p0, pq, pu) = dispatch_ime(&mut rt, &mut ime, Ime::Preedit(String::new(), None, Vec::new()), now);
    assert_eq!(p0, ImeOutcome { redraw: false, sync_area: false });
    assert!(pq && pu);
    let (c0, cq, cu) = dispatch_ime(&mut rt, &mut ime, Ime::Commit(String::new()), now);
    assert_eq!(c0, ImeOutcome { redraw: false, sync_area: false });
    assert!(cq && cu);

    // First Enabled wakes & delivers; steady repeat stays quiet.
    let (e1, eq1, eu1) = dispatch_ime(&mut rt, &mut ime, Ime::Enabled, now);
    assert_eq!(e1, ImeOutcome { redraw: true, sync_area: false });
    assert!(!eq1 && !eu1);
    let (e2, eq2, eu2) = dispatch_ime(&mut rt, &mut ime, Ime::Enabled, now);
    assert_eq!(e2, ImeOutcome { redraw: false, sync_area: false });
    assert!(eq2 && eu2);

    // First Disabled wakes & delivers; steady repeat stays quiet.
    let (d1, dq1, du1) = dispatch_ime(&mut rt, &mut ime, Ime::Disabled, now);
    assert_eq!(d1, ImeOutcome { redraw: true, sync_area: false });
    assert!(!dq1 && !du1);
    let (d2, dq2, du2) = dispatch_ime(&mut rt, &mut ime, Ime::Disabled, now);
    assert_eq!(d2, ImeOutcome { redraw: false, sync_area: false });
    assert!(dq2 && du2);

    rt.frame(0.0);
    assert_eq!(rt.state.heard, vec![Ime::Enabled, Ime::Disabled]);
    rt.state.heard.clear();

    // Preedit -> Commit -> Disabled without an explicit Enabled still delivers Disabled once.
    assert!(dispatch_ime(&mut rt, &mut ime, Ime::Preedit("か".into(), Some((0, 3)), Vec::new()), now).0.redraw);
    assert!(dispatch_ime(&mut rt, &mut ime, Ime::Commit("家".into()), now).0.redraw);
    assert!(dispatch_ime(&mut rt, &mut ime, Ime::Disabled, now).0.redraw);
    let (d3, dq3, du3) = dispatch_ime(&mut rt, &mut ime, Ime::Disabled, now);
    assert_eq!(d3, ImeOutcome { redraw: false, sync_area: false });
    assert!(dq3 && du3);

    rt.frame(0.0);
    assert_eq!(
        rt.state.heard,
        vec![
            Ime::Preedit("か".into(), Some((0, 3)), Vec::new()),
            Ime::Commit("家".into()),
            Ime::Disabled,
        ],
    );
}

#[test]
fn idle_empty_preedit_preserves_pending_dead_key() {
    use winit::keyboard::{Key as WKey, NamedKey};

    let now = crate::time::now();
    let (mut rt, mut ime) = focused_field_runtime();

    let dead = WKey::Dead(Some('^'));
    let esc = WKey::Named(NamedKey::Escape);
    assert!(!ime.step_dead_key_parts(&dead, None, true, false));

    // Idle empty preedit reply from Wayland done must not clear a pending dead key.
    let (outcome, quiet, untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit(String::new(), None, Vec::new()),
        now,
    );
    assert_eq!(outcome, ImeOutcome { redraw: false, sync_area: false });
    assert!(quiet && untouched);
    assert!(ime.step_dead_key_parts(&esc, None, true, false), "pending dead key should still swallow Escape");

    // A real non-empty preedit resets the pending dead key.
    assert!(!ime.step_dead_key_parts(&dead, None, true, false));
    assert!(dispatch_ime(&mut rt, &mut ime, Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()), now).0.redraw);
    assert!(!ime.step_dead_key_parts(&esc, None, true, false), "real preedit must reset pending dead key");
}

#[test]
fn direct_runtime_preedit_cancelled_through_host_still_redraws() {
    let now = crate::time::now();
    let (mut rt, mut ime) = focused_field_runtime();

    // Composition queued directly on Runtime without updating ImeSync::composing.
    rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    let (cancel, quiet, untouched) = dispatch_ime(
        &mut rt,
        &mut ime,
        Ime::Preedit(String::new(), None, Vec::new()),
        now,
    );
    assert_eq!(cancel, ImeOutcome { redraw: true, sync_area: false });
    assert!(!quiet && !untouched);
    rt.frame(0.0);
    assert_eq!(rt.state.field.preedit(), None);
}

#[test]
fn should_reread_dark_on_focus_skips_blur_cli_theme_and_pinned_color_scheme() {
    use crate::ColorScheme;
    use crate::window::host::Host;

    // Only focused windows without --theme whose effective scheme is System re-sample OS dark mode.
    assert!(Host::should_reread_dark_on_focus(true, false, ColorScheme::System, ColorScheme::System));
    assert!(!Host::should_reread_dark_on_focus(false, false, ColorScheme::System, ColorScheme::System));
    assert!(!Host::should_reread_dark_on_focus(true, true, ColorScheme::System, ColorScheme::System));
    assert!(!Host::should_reread_dark_on_focus(true, false, ColorScheme::Dark, ColorScheme::System));
    assert!(!Host::should_reread_dark_on_focus(true, false, ColorScheme::Light, ColorScheme::System));
    assert!(!Host::should_reread_dark_on_focus(true, false, ColorScheme::System, ColorScheme::Dark));
    assert!(!Host::should_reread_dark_on_focus(true, false, ColorScheme::System, ColorScheme::Light));
}
