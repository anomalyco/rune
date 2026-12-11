use super::{deliver_layer_ime, layer_resize_scale, sync_layer_ime};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, el, text_input};

#[test]
fn layer_resize_scale_keeps_window_scale_under_zoom() {
    fn view(_: &u8, cx: &mut Cx<u8>) -> El {
        cx.zoom(1.5);
        el().w_full().h_full()
    }
    let mut rt = Runtime::new(0u8, view, (400.0, 120.0), Env { scale: 2.0, system_dark: false });
    rt.frame(0.0);
    assert_eq!(rt.window_scale(), 2.0);
    assert_eq!(rt.env.scale, 3.0);

    // Resizing the layer surface without a scale event keeps the display's backing scale
    // instead of feeding `env.scale` back into `set_viewport` and compounding zoom.
    for size in [(500.0, 200.0), (600.0, 250.0)] {
        let scale = layer_resize_scale(rt.core());
        assert_eq!(scale, 2.0);
        rt.set_viewport(size, scale);
        rt.frame(0.0);
        assert_eq!(rt.window_scale(), 2.0);
        assert_eq!(rt.env.scale, 3.0);
        assert_eq!(rt.core().window_viewport(), size);
    }

    // After a display scale change, the next resize uses the updated backing scale.
    rt.set_viewport((600.0, 250.0), 1.0);
    rt.frame(0.0);
    assert_eq!(layer_resize_scale(rt.core()), 1.0);
}

/// AppKit reports a panel ordered in without a fade as occluded until its occlusion update lands
/// some milliseconds later: the shown overlay's first frames draw anyway, instead of waiting out
/// `OCCLUDED_RETRY`. A visible reading, or a hide, ends that; then an occluded reading counts.
#[cfg(target_os = "macos")]
#[test]
fn a_shown_overlay_draws_through_the_occluded_reading_right_after_its_order_in() {
    use super::super::{AppSpec, Overlay, OverlaySpec, Presence, frame};
    fn view(_: &(), _: &mut Cx<()>) -> El { el() }
    let app = AppSpec::new("reveal", (40.0, 20.0), || (), view);
    let (mut overlay, _) = Overlay::new(OverlaySpec::new("reveal", app.size, view), (), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.dirty = true;
    overlay.prime.arm(); // as `show_fading` does once it orders the panel in
    let reading = overlay.occlusion_reading(true);
    overlay.set_occluded(reading);
    assert!(!overlay.presence.occluded(), "the order-in's own occluded reading doesn't count");
    let gate = frame::Gate {
        prewarm: false, occluded: overlay.presence.occluded(), awaiting_frame: false, dirty: true,
        idle: false, retry: overlay.backoff.deadline(), missed_this_turn: false, held: false,
    };
    assert_eq!(frame::turn(gate, crate::time::now), frame::Turn::Draw, "the reveal frame draws at once");
    assert!(!overlay.occlusion_reading(false));
    assert!(!overlay.prime.presumes(), "AppKit's visible reading ends the presumption");
    assert!(overlay.occlusion_reading(true), "a panel covered later reads as covered");

    overlay.prime.arm();
    overlay.hide();
    assert!(!overlay.prime.presumes(), "a hide ends the presumption");
    overlay.prime.arm();
    overlay.prime.spend();
    overlay.prime.spend();
    assert!(overlay.occlusion_reading(true), "after its two frames, a covered panel reads as covered");
}

#[test]
fn layer_shell_ime_routes_preedit_commit_and_cursor_rect_through_ime_sync() {
    use crate::input::host_events::ImeSync;
    use crate::platform::layer_shell_machine::text_input::{self, CursorRect, Effect, Event};

    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        el().w_full().h_full().child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(200.0, 32.0)
                .on_edit(|e: &mut TextEdit| e),
        )
    }

    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(edit, view, (300.0, 100.0), Env { scale: 2.0, system_dark: false });
    rt.frame(0.0);
    let area = rt.core().ime_area.expect("focused text field publishes an IME cursor area");
    let expected_rect = CursorRect::from_logical(area);

    let mut ime_sync = ImeSync::default();
    let mut ti = text_input::State::default();
    let mut wire = Vec::new();

    // 1. Keyboard focus arrives before zwp_text_input_v3.enter: sync records desired state.
    let queued = sync_layer_ime(rt.core_mut(), &mut ime_sync, true, false, |step| {
        let mut out = None;
        for effect in text_input::step(&mut ti, Event::Sync(step)) {
            if let Effect::Ime(ev) = effect { out = Some(ev); } else { wire.push(effect); }
        }
        out
    });
    assert!(!queued);
    assert!(wire.is_empty(), "no wire requests before enter");

    // 2. zwp_text_input_v3.enter replays enable + content_type + cursor_rect in one commit and
    //    delivers Ime::Enabled (which invalidates ImeSync's cached area).
    for effect in text_input::step(&mut ti, Event::Enter { ours: true }) {
        match effect {
            Effect::Ime(ev) => deliver_layer_ime(rt.core_mut(), &mut ime_sync, ev),
            other => wire.push(other),
        }
    }
    assert_eq!(wire, vec![
        Effect::Enable,
        Effect::SetContentType(crate::ImePurpose::Normal),
        Effect::SetCursorRectangle(expected_rect),
        Effect::Commit,
    ]);
    wire.clear();
    rt.frame(0.0);

    // 3. Next frame's sync sees the invalidated ImeSync area, but text_input deduplicates the
    //    unchanged cursor rectangle so no redundant commit is sent.
    let _ = sync_layer_ime(rt.core_mut(), &mut ime_sync, true, false, |step| {
        let mut out = None;
        for effect in text_input::step(&mut ti, Event::Sync(step)) {
            if let Effect::Ime(ev) = effect { out = Some(ev); } else { wire.push(effect); }
        }
        out
    });
    assert!(wire.is_empty(), "unchanged cursor rect after Ime::Enabled must not commit again");

    // 4. Preedit + done updates the focused field's preedit.
    let _ = text_input::step(&mut ti, Event::Preedit { text: Some("にほん".into()), cursor_begin: 0, cursor_end: 9 });
    for effect in text_input::step(&mut ti, Event::Done) {
        if let Effect::Ime(ev) = effect { deliver_layer_ime(rt.core_mut(), &mut ime_sync, ev); }
    }
    rt.frame(0.0);
    assert_eq!(rt.state.preedit(), Some(("にほん", Some((0, 9)))));

    // 5. Combined commit + next preedit in one done commits the first clause and starts the next.
    let _ = text_input::step(&mut ti, Event::Commit { text: Some("日本".into()) });
    let _ = text_input::step(&mut ti, Event::Preedit { text: Some("ご".into()), cursor_begin: 0, cursor_end: 3 });
    for effect in text_input::step(&mut ti, Event::Done) {
        if let Effect::Ime(ev) = effect { deliver_layer_ime(rt.core_mut(), &mut ime_sync, ev); }
    }
    rt.frame(0.0);
    assert_eq!(rt.state.text, "日本");
    assert_eq!(rt.state.preedit(), Some(("ご", Some((0, 3)))));

    // 6. Final commit clears preedit and appends the remaining text.
    let _ = text_input::step(&mut ti, Event::Commit { text: Some("語".into()) });
    for effect in text_input::step(&mut ti, Event::Done) {
        if let Effect::Ime(ev) = effect { deliver_layer_ime(rt.core_mut(), &mut ime_sync, ev); }
    }
    rt.frame(0.0);
    assert_eq!(rt.state.text, "日本語");
    assert_eq!(rt.state.preedit(), None);
}

#[test]
fn sync_layer_ime_cancels_native_compose_on_programmatic_focus_move_without_disable_enable() {
    use crate::input::host_events::ImeSync;
    use crate::platform::layer_shell_machine::text_input::{self, CursorRect, Effect, Event};
    use crate::col;

    #[derive(Default)]
    struct S {
        first: TextEdit,
        second: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(240.0, 120.0)
            .child(text_input(&s.first, st).key("first").size(200.0, 32.0).on_edit(|s: &mut S| &mut s.first))
            .child(text_input(&s.second, st).key("second").size(200.0, 32.0).on_edit(|s: &mut S| &mut s.second))
    }

    let mut first = TextEdit::new("");
    first.focused = true;
    let mut rt = Runtime::new(S { first, ..Default::default() }, view, (240.0, 120.0), Env::default());
    rt.frame(0.0);

    let mut ime_sync = ImeSync::default();
    let mut ti = text_input::State::default();
    let _ = text_input::step(&mut ti, Event::Enter { ours: true });
    let _ = sync_layer_ime(rt.core_mut(), &mut ime_sync, true, false, |step| {
        let _ = text_input::step(&mut ti, Event::Sync(step));
        None
    });

    // Programmatic field switch while native layer-shell compose is active resets compose and
    // updates the cursor rectangle without emitting Disable/Enable on zwp_text_input_v3.
    rt.update(|_, tx| tx.focus("second", false));
    rt.frame(0.0);
    let second_rect = CursorRect::from_logical(rt.core().ime_area.expect("second cursor area"));
    let mut effects = Vec::new();
    let _ = sync_layer_ime(rt.core_mut(), &mut ime_sync, true, true, |step| {
        effects.extend(text_input::step(&mut ti, Event::Sync(step)));
        None
    });
    if !cfg!(target_os = "android") {
        assert_eq!(
            effects,
            vec![Effect::ResetCompose, Effect::SetCursorRectangle(second_rect), Effect::Commit],
        );
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn surface_input_cancel_cancels_active_drag_without_clicking_and_allows_next_tap() {
    use super::super::{AppSpec, Overlay, OverlayOptions, OverlaySpec, Presence};
    use crate::platform::layer_shell::Input;
    use crate::{Drag, OverlayInput, Phase, col};

    #[derive(Default)]
    struct S {
        drag_ups: Vec<bool>,
        presses: u32,
        btn_presses: u32,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 120.0)
            .child(
                el().key("drag").size(200.0, 60.0).hit()
                    .on_press(|s: &mut S| s.presses += 1)
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        if d.phase == Phase::Up { s.drag_ups.push(d.cancelled()); }
                    }),
            )
            .child(
                el().key("btn").size(200.0, 60.0).hit()
                    .on_press(|s: &mut S| s.btn_presses += 1),
            )
    }

    let app = AppSpec::new("layer-cancel", (200.0, 120.0), S::default, view);
    let spec = OverlaySpec::new("layer-cancel", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, S::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    // 1. Touch down + drag + compositor cancel delivers one cancelled Up and no click.
    for ev in [Input::Move(20.0, 20.0), Input::Button(true), Input::Move(70.0, 20.0)] {
        overlay.surface_input(ev);
    }
    overlay.rt.frame(0.0);
    overlay.surface_input(Input::Cancel);
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.drag_ups, [true], "Input::Cancel must cancel an active drag");
    assert_eq!(overlay.rt.state.presses, 0, "Input::Cancel must not fire on_press");
    assert!(overlay.rt.pointer().is_none(), "Input::Cancel must clear pointer hover");
    assert!(!overlay.rt.pressing());

    // 2. Cancelled press on a plain button does not fire on_press.
    overlay.surface_input(Input::Move(20.0, 90.0));
    overlay.surface_input(Input::Button(true));
    overlay.rt.frame(0.0);
    overlay.surface_input(Input::Cancel);
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.btn_presses, 0, "cancelled button touch must not click");

    // 3. A subsequent normal tap after cancel succeeds cleanly.
    for ev in [Input::Move(20.0, 90.0), Input::Button(true), Input::Button(false), Input::Leave] {
        overlay.surface_input(ev);
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.btn_presses, 1, "subsequent tap after cancel must still click");
}
