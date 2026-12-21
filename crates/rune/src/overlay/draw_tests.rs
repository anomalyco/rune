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

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn surface_input_held_press_blur_ignores_orphaned_release_and_allows_stationary_click() -> std::io::Result<()> {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use rune_wayland::{Connection, Proxy};
    use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

    use super::super::{AppSpec, Overlay, OverlayOptions, OverlaySpec, Placement, Presence, ScreenEdge};
    use crate::el::Align;
    use crate::platform::layer_shell::{Input, LayerSurface};
    use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
    use crate::{KeyPolicy, OverlayInput};

    const BTN_LEFT: u32 = 0x110;
    const RELEASED: u32 = 0;
    const PRESSED: u32 = 1;
    let fixed = |v: i32| (v << 8) as u32;

    let (client, mut server) = UnixStream::pair()?;
    let server_tx = server.try_clone()?;
    let surface_id_out = Arc::new(AtomicU32::new(0));
    let pointer_id_out = Arc::new(AtomicU32::new(0));
    let keyboard_id_out = Arc::new(AtomicU32::new(0));
    let surface_srv = Arc::clone(&surface_id_out);
    let pointer_srv = Arc::clone(&pointer_id_out);
    let keyboard_srv = Arc::clone(&keyboard_id_out);

    let server_thread = std::thread::spawn(move || {
        let mut registry_id = 0u32;
        let mut shell_id = 0u32;
        let mut seat_id = 0u32;
        let mut header = [0u8; 8];
        while server.read_exact(&mut header).is_ok() {
            let sender_id = u32_at(&header, 0);
            let word1 = u32_at(&header, 4);
            let size = (word1 >> 16) as usize;
            let opcode = (word1 & 0xffff) as u16;
            if size < 8 {
                break;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                break;
            }
            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                registry_id = u32_at(&payload, 0);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 6u32),
                    (2, "zwlr_layer_shell_v1", 4),
                    (3, "wl_seat", 8),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, registry_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if sender_id == registry_id && registry_id != 0 && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let str_len = u32_at(&payload, 4) as usize;
                let str_padded = (str_len + 3) & !3;
                let new_id_off = 8 + str_padded + 4;
                if payload.len() >= new_id_off + 4 {
                    let new_id = u32_at(&payload, new_id_off);
                    if name == 2 {
                        shell_id = new_id;
                    } else if name == 3 {
                        seat_id = new_id;
                        // Pointer (1) | Keyboard (2)
                        send_msg(&mut server, new_id, 0, &3u32.to_ne_bytes()).ok();
                    }
                }
            } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 8 {
                let layer_id = u32_at(&payload, 0);
                surface_srv.store(u32_at(&payload, 4), Ordering::Release);
                let mut cfg = Vec::new();
                push_u32(&mut cfg, 1);
                push_u32(&mut cfg, 200);
                push_u32(&mut cfg, 100);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if sender_id == seat_id && seat_id != 0 && payload.len() >= 4 {
                if opcode == 0 {
                    pointer_srv.store(u32_at(&payload, 0), Ordering::Release);
                } else if opcode == 1 {
                    keyboard_srv.store(u32_at(&payload, 0), Ordering::Release);
                }
            }
        }
    });

    let Ok(host) = Connection::from_socket(client) else {
        drop(server_tx);
        server_thread.join().unwrap();
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions {
        input: OverlayInput::All,
        keys: KeyPolicy::OnDemand,
        ..Default::default()
    };
    let layer = LayerSurface::new(display, "test-surface-input-blur", placement, true, &options, None, false)
        .expect("layer surface");

    // Declare `layer` before `host` so Rust drops `layer` before the owning Wayland connection
    // even if an assertion panics or an IO helper returns early.
    struct WireSurface {
        layer: LayerSurface,
        host: Connection,
        server_tx: UnixStream,
        server_thread: std::thread::JoinHandle<()>,
    }
    let mut ws = WireSurface { layer, host, server_tx, server_thread };
    while !ws.layer.is_configured() && ws.layer.is_live() {
        host_read_once(&ws.host);
        let _ = ws.layer.dispatch();
    }
    assert!(ws.layer.is_configured());
    ws.host.flush().unwrap();
    for _ in 0..400 {
        if surface_id_out.load(Ordering::Acquire) != 0
            && pointer_id_out.load(Ordering::Acquire) != 0
            && keyboard_id_out.load(Ordering::Acquire) != 0
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let surface_id = surface_id_out.load(Ordering::Acquire);
    let pointer_id = pointer_id_out.load(Ordering::Acquire);
    let keyboard_id = keyboard_id_out.load(Ordering::Acquire);
    assert!(surface_id != 0 && pointer_id != 0 && keyboard_id != 0, "surface, pointer, and keyboard must bind");

    #[derive(Default)]
    struct S {
        presses: u32,
        hovered: bool,
        hover_events: Vec<bool>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("btn")
            .size(200.0, 100.0)
            .hit()
            .on_hover_change(|s: &mut S, inside, _| {
                s.hovered = inside;
                s.hover_events.push(inside);
            })
            .on_press(|s: &mut S| s.presses += 1)
    }

    let app = AppSpec::new("layer-blur-click", (200.0, 100.0), S::default, view);
    let spec = OverlaySpec::new("layer-blur-click", app.size, view).options(options);
    let (mut overlay, _) = Overlay::new(spec, S::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    let send_btn = |tx: &mut UnixStream, serial: u32, time: u32, state: u32| -> std::io::Result<()> {
        let mut p = Vec::new();
        push_u32(&mut p, serial);
        push_u32(&mut p, time);
        push_u32(&mut p, BTN_LEFT);
        push_u32(&mut p, state);
        send_msg(tx, pointer_id, 3, &p)?;
        send_msg(tx, pointer_id, 5, &[])
    };

    // 1. Pointer enters, keyboard focuses surface, and primary button is pressed and held.
    let mut ptr_enter = Vec::new();
    push_u32(&mut ptr_enter, 1);
    push_u32(&mut ptr_enter, surface_id);
    push_u32(&mut ptr_enter, fixed(140));
    push_u32(&mut ptr_enter, fixed(60));
    send_msg(&mut ws.server_tx, pointer_id, 0, &ptr_enter)?;
    send_msg(&mut ws.server_tx, pointer_id, 5, &[])?;
    let mut kbd_enter = Vec::new();
    push_u32(&mut kbd_enter, 2);
    push_u32(&mut kbd_enter, surface_id);
    push_u32(&mut kbd_enter, 0);
    send_msg(&mut ws.server_tx, keyboard_id, 1, &kbd_enter)?;
    send_btn(&mut ws.server_tx, 3, 100, PRESSED)?;
    host_read_once(&ws.host);
    for ev in ws.layer.dispatch().input {
        overlay.surface_input(ev);
    }
    overlay.rt.frame(0.0);
    assert!(overlay.rt.pressing(), "button press must be active before blur");
    assert!(overlay.rt.state.hovered, "pointer must hover button while focused");
    assert_eq!(overlay.rt.state.presses, 0);

    // 2. Keyboard leaves while button is held: OverlayCore::surface_input cancels in-flight press.
    let mut kbd_leave = Vec::new();
    push_u32(&mut kbd_leave, 4);
    push_u32(&mut kbd_leave, surface_id);
    send_msg(&mut ws.server_tx, keyboard_id, 2, &kbd_leave)?;
    host_read_once(&ws.host);
    let blur = ws.layer.dispatch().input;
    assert!(matches!(blur.as_slice(), [Input::Focus(false)]));
    for ev in blur {
        overlay.surface_input(ev);
    }
    overlay.rt.frame(0.0);
    assert!(!overlay.rt.pressing(), "blur must cancel in-flight press");
    assert!(
        overlay.rt.pointer().is_some_and(|(x, y)| (x - 140.0).abs() < 1e-3 && (y - 60.0).abs() < 1e-3),
        "keyboard blur without pointer leave must keep runtime pointer position",
    );
    assert!(overlay.rt.state.hovered, "keyboard blur without pointer leave must keep hover");
    assert_eq!(overlay.rt.state.hover_events, vec![true]);
    assert_eq!(overlay.rt.state.presses, 0);
    let hover_events_after_blur = overlay.rt.state.hover_events.len();

    // 3. Releasing the held button emits only Button(false) with no Move; OverlayCore::surface_input
    //    ignores the orphaned release and keeps hover unchanged while the pointer stays on surface.
    send_btn(&mut ws.server_tx, 5, 140, RELEASED)?;
    host_read_once(&ws.host);
    let release = ws.layer.dispatch().input;
    assert!(
        matches!(release.as_slice(), [Input::Button(false)]),
        "button release must emit only Button(false) without a preceding Move"
    );
    for ev in release {
        overlay.surface_input(ev);
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.presses, 0, "orphaned release must not fire on_press");
    assert!(!overlay.rt.pressing());
    assert!(
        overlay.rt.pointer().is_some_and(|(x, y)| (x - 140.0).abs() < 1e-3 && (y - 60.0).abs() < 1e-3),
        "orphaned release must keep runtime pointer position",
    );
    assert!(overlay.rt.state.hovered, "hover must stay on while pointer remains on surface");
    assert_eq!(
        overlay.rt.state.hover_events.len(),
        hover_events_after_blur,
        "orphaned release must not emit spurious hover events",
    );

    // 4. The next stationary press + release fires on_press through OverlayCore::surface_input.
    send_btn(&mut ws.server_tx, 6, 200, PRESSED)?;
    send_btn(&mut ws.server_tx, 7, 220, RELEASED)?;
    host_read_once(&ws.host);
    let click = ws.layer.dispatch().input;
    assert!(
        matches!(
            click.as_slice(),
            [Input::Move(x, y), Input::Button(true), Input::Button(false)]
                if (*x - 140.0).abs() < 1e-3 && (*y - 60.0).abs() < 1e-3
        ),
        "stationary click must emit Move(140, 60) before Button(true) only"
    );
    for ev in click {
        overlay.surface_input(ev);
    }
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.presses, 1, "stationary click after blur must fire on_press");

    let WireSurface { layer, host, server_tx, server_thread } = ws;
    drop(layer);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn window_focus_keep_hover_preserves_hover_and_cancels_active_drag() {
    use std::time::Duration;
    use crate::{Drag, Phase, col};

    #[derive(Default)]
    struct S {
        imm_hover: Vec<bool>,
        delayed_hover: Vec<bool>,
        drag_ups: Vec<bool>,
        presses: u32,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 120.0)
            .child(
                el().key("imm").size(200.0, 60.0).hit()
                    .on_hover_change(|s: &mut S, inside, _| s.imm_hover.push(inside))
                    .on_press(|s: &mut S| s.presses += 1)
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        if d.phase == Phase::Up { s.drag_ups.push(d.cancelled()); }
                    }),
            )
            .child(
                el().key("delayed").size(200.0, 60.0).hit()
                    .on_hover_change(|s: &mut S, inside, _| s.delayed_hover.push(inside))
                    .hover_delays(Duration::from_millis(40), Duration::from_millis(100)),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Immediate hover survives keyboard blur with keep_hover; hover_paused stays false.
    rt.pointer_move(20.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.imm_hover, [true]);
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, true));
    rt.frame(0.0);
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, false));
    rt.frame(0.0);
    assert!(!rt.window_focused());
    assert!(!rt.core().pointer.hover_paused);
    assert!(rt.pointer().is_some());
    assert_eq!(rt.state.imm_hover, [true]);

    // 2. Active drag/press is cancelled on focused blur, and a repeat unfocused blur also cancels
    //    a newly held button while preserving hover and pointer position.
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, true));
    rt.frame(0.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(70.0, 20.0);
    rt.frame(0.0);
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, false));
    rt.frame(0.0);
    assert_eq!(rt.state.drag_ups, [true]);
    assert_eq!(rt.state.presses, 0);
    assert!(!rt.pressing() && !rt.core().any_button_down() && !rt.pointer_captured());
    assert!(rt.pointer().is_some());
    assert_eq!(rt.state.imm_hover, [true]);

    rt.pointer_down(70.0, 20.0);
    rt.frame(0.0);
    assert!(rt.pressing());
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, false));
    rt.frame(0.0);
    assert!(!rt.pressing() && !rt.core().any_button_down());
    assert_eq!(rt.state.presses, 0);
    assert!(rt.pointer().is_some());
    assert_eq!(rt.state.imm_hover, [true]);

    // Subsequent pointer_leave fires `false` exactly once.
    rt.pointer_leave();
    rt.frame(0.0);
    assert_eq!(rt.state.imm_hover, [true, false]);

    // 3. Delayed hover: both pending enter wait and active delayed hover survive keep_hover blur,
    //    and a real pointer_leave fires `false` once.
    rt.pointer_move(20.0, 80.0);
    rt.frame(0.02);
    assert!(rt.state.delayed_hover.is_empty());
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, true));
    rt.frame(0.0);
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, false));
    rt.frame(0.0);
    assert!(!rt.core().pointer.hover_paused);
    assert!(rt.state.delayed_hover.is_empty());
    rt.frame(0.03);
    assert_eq!(rt.state.delayed_hover, [true]);
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, true));
    rt.frame(0.0);
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, false));
    rt.frame(0.2);
    assert!(!rt.core().pointer.hover_paused);
    assert_eq!(rt.state.delayed_hover, [true]);
    rt.pointer_leave();
    rt.frame(0.0);
    rt.frame(0.15);
    assert_eq!(rt.state.delayed_hover, [true, false]);

    // 4. Regular `window_focus(false)` still ends hover and pauses hover delays.
    rt.pointer_move(20.0, 80.0);
    rt.frame(0.05);
    assert_eq!(rt.state.delayed_hover, [true, false, true]);
    rt.window_focus(true);
    rt.window_focus(false);
    rt.frame(0.0);
    assert!(rt.core().pointer.hover_paused);
    assert!(rt.pointer().is_none());
    assert_eq!(rt.state.delayed_hover, [true, false, true, false]);
}

#[test]
fn window_focus_keep_hover_finishes_deferred_pointer_leave_from_capture() {
    #[derive(Default)]
    struct S {
        hover: Vec<bool>,
        presses: u32,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("btn").size(200.0, 80.0).hit()
            .on_hover_change(|s: &mut S, inside, _| s.hover.push(inside))
            .on_press(|s: &mut S| s.presses += 1)
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(20.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.hover, [true]);

    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, true));
    rt.frame(0.0);
    rt.pointer_down(20.0, 20.0);
    rt.frame(0.0);
    assert!(rt.pressing());

    // Leaving during capture retains coordinates, `pointer.left()`, and hover until capture ends.
    rt.pointer_leave();
    rt.frame(0.0);
    assert!(rt.core().pointer_left());
    assert!(rt.pointer().is_some());
    assert_eq!(rt.state.hover, [true]);

    // Keyboard blur cancels capture and must finish the deferred leave instead of resurrecting hover.
    rt.with_scoped_driver(|c, a| c.window_focus_keep_hover(a, false));
    rt.frame(0.0);
    assert!(!rt.pressing() && !rt.core().any_button_down());
    assert_eq!(rt.state.presses, 0);
    assert!(!rt.core().pointer_left());
    assert!(rt.pointer().is_none(), "stale pointer_pos must be cleared after deferred leave");
    assert!(rt.core().pointer.hovered.is_none());
    assert_eq!(rt.state.hover, [true, false], "hover must not resurrect after deferred leave");
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn surface_input_focus_blur_keeps_hover_until_leave() {
    use super::super::{AppSpec, Overlay, OverlayOptions, OverlaySpec, Presence};
    use crate::platform::layer_shell::Input;
    use crate::{Drag, OverlayInput, Phase};

    #[derive(Default)]
    struct S {
        hover: Vec<bool>,
        drag_ups: Vec<bool>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("btn").size(200.0, 80.0).hit()
            .on_hover_change(|s: &mut S, inside, _| s.hover.push(inside))
            .on_drag(|s: &mut S, d: &mut Drag, _| {
                if d.phase == Phase::Up { s.drag_ups.push(d.cancelled()); }
            })
    }

    let app = AppSpec::new("layer-hover", (200.0, 80.0), S::default, view);
    let spec = OverlaySpec::new("layer-hover", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, S::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    overlay.surface_input(Input::Move(20.0, 20.0));
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.hover, [true]);

    overlay.surface_input(Input::Focus(true));
    overlay.rt.frame(0.0);
    overlay.surface_input(Input::Focus(false));
    overlay.rt.frame(0.0);
    assert!(!overlay.rt.window_focused());
    assert!(!overlay.rt.core().pointer.hover_paused);
    assert_eq!(overlay.rt.state.hover, [true]);

    // Active drag + repeat unfocused `Input::Focus(false)` cancels drag while preserving hover.
    for ev in [Input::Button(true), Input::Move(70.0, 20.0)] {
        overlay.surface_input(ev);
    }
    overlay.rt.frame(0.0);
    overlay.surface_input(Input::Focus(false));
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.drag_ups, [true]);
    assert!(!overlay.rt.pressing());
    assert!(overlay.rt.pointer().is_some());
    assert_eq!(overlay.rt.state.hover, [true]);

    overlay.surface_input(Input::Leave);
    overlay.rt.frame(0.0);
    assert!(overlay.rt.pointer().is_none());
    assert_eq!(overlay.rt.state.hover, [true, false]);
}

#[test]
fn overlay_whole_frame_guards_non_identity_spatial_nodes_and_resets_present_damage() {
    use crate::window::damage::{GlyphAtlas, PresentDamage, PresentInput};

    assert!(!super::overlay_requires_whole_frame(false, false, false, false, false, false, false));
    assert!(super::overlay_requires_whole_frame(false, false, false, false, true, false, false));
    assert!(super::overlay_requires_whole_frame(false, false, false, false, false, true, false));
    assert!(super::overlay_requires_whole_frame(false, false, false, false, false, false, true));

    let mut planner = PresentDamage::default();
    let input = |whole: bool| PresentInput {
        size: (120, 80),
        swap: 1,
        fade_stops: [0.0, 0.0],
        atlas: GlyphAtlas::default(),
        instances_only: !whole,
    };
    let clean = super::overlay_requires_whole_frame(false, false, false, false, false, false, false);
    assert_eq!(planner.plan_and_commit_with(&[], input(clean), false), None);
    #[cfg(feature = "partial-damage")]
    assert_eq!(planner.plan_and_commit_with(&[], input(clean), false), Some(vec![[0, 0, 1, 1]]));

    // Active and just-retired non-identity spatial nodes force whole present and reset baseline.
    let active = super::overlay_requires_whole_frame(false, false, false, false, false, true, true);
    let retired = super::overlay_requires_whole_frame(false, false, false, false, true, false, false);
    assert_eq!(planner.plan_and_commit_with(&[], input(active), false), None);
    assert_eq!(planner.plan_and_commit_with(&[], input(retired), false), None);

    // Next clean frame re-seeds whole (baseline was reset) before narrowing to 1x1 again.
    assert_eq!(planner.plan_and_commit_with(&[], input(clean), false), None);
    #[cfg(feature = "partial-damage")]
    assert_eq!(planner.plan_and_commit_with(&[], input(clean), false), Some(vec![[0, 0, 1, 1]]));
}
