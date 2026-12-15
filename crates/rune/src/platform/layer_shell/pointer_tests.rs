//! Wire-level tests for stationary `wl_pointer.button` presses on a Wayland layer-shell surface
//! after `wl_keyboard.leave` (or an intervening `wl_touch` tap) clears runtime pointer state
//! while the pointer remains over the surface.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;

use wayland_client::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::{Input, LayerSurface};
use crate::el::{Align, Cursor};
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::wayland::wire_test_support::{host_read_once, push_str, push_u32, send_msg, u32_at};
use crate::{Cx, El, Env, KeyPolicy, OverlayOptions, Runtime, el};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const RELEASED: u32 = 0;
const PRESSED: u32 = 1;

fn fixed(v: i32) -> u32 {
    (v << 8) as u32
}

fn describe(input: &[Input]) -> Vec<String> {
    input
        .iter()
        .map(|ev| match ev {
            Input::Move(x, y) => format!("move({x},{y})"),
            Input::Button(down) => format!("button({down})"),
            Input::Secondary(down) => format!("secondary({down})"),
            Input::ExtraButton(btn, down) => format!("extra({btn:?},{down})"),
            Input::Focus(focused) => format!("focus({focused})"),
            Input::Leave => "leave".into(),
            Input::Cancel => "cancel".into(),
            _ => "other".into(),
        })
        .collect()
}

fn send_pointer_enter(
    tx: &mut UnixStream,
    pointer_id: u32,
    serial: u32,
    surface_id: u32,
    x: i32,
    y: i32,
) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, surface_id);
    push_u32(&mut payload, fixed(x));
    push_u32(&mut payload, fixed(y));
    send_msg(tx, pointer_id, 0, &payload)?;
    send_msg(tx, pointer_id, 5, &[])
}

fn send_pointer_motion(tx: &mut UnixStream, pointer_id: u32, time: u32, x: i32, y: i32) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, time);
    push_u32(&mut payload, fixed(x));
    push_u32(&mut payload, fixed(y));
    send_msg(tx, pointer_id, 2, &payload)?;
    send_msg(tx, pointer_id, 5, &[])
}

fn send_pointer_button(
    tx: &mut UnixStream,
    pointer_id: u32,
    serial: u32,
    time: u32,
    button: u32,
    state: u32,
) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, time);
    push_u32(&mut payload, button);
    push_u32(&mut payload, state);
    send_msg(tx, pointer_id, 3, &payload)?;
    send_msg(tx, pointer_id, 5, &[])
}

fn send_keyboard_enter(tx: &mut UnixStream, keyboard_id: u32, serial: u32, surface_id: u32) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, surface_id);
    push_u32(&mut payload, 0); // empty keys array
    send_msg(tx, keyboard_id, 1, &payload)
}

fn send_keyboard_leave(tx: &mut UnixStream, keyboard_id: u32, serial: u32, surface_id: u32) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, surface_id);
    send_msg(tx, keyboard_id, 2, &payload)
}

#[allow(clippy::too_many_arguments)]
fn send_touch_down(
    tx: &mut UnixStream,
    touch_id: u32,
    serial: u32,
    time: u32,
    surface_id: u32,
    id: i32,
    x: i32,
    y: i32,
) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, time);
    push_u32(&mut payload, surface_id);
    push_u32(&mut payload, id as u32);
    push_u32(&mut payload, fixed(x));
    push_u32(&mut payload, fixed(y));
    send_msg(tx, touch_id, 0, &payload)
}

fn send_touch_up(tx: &mut UnixStream, touch_id: u32, serial: u32, time: u32, id: i32) -> std::io::Result<()> {
    let mut payload = Vec::new();
    push_u32(&mut payload, serial);
    push_u32(&mut payload, time);
    push_u32(&mut payload, id as u32);
    send_msg(tx, touch_id, 1, &payload)
}

struct WireHarness {
    host: Connection,
    server_tx: UnixStream,
    server_thread: std::thread::JoinHandle<()>,
    layer: LayerSurface,
    surface_id: u32,
    pointer_id: u32,
    keyboard_id: u32,
    touch_id: u32,
}

impl WireHarness {
    fn start(namespace: &str) -> std::io::Result<Option<Self>> {
        let (client, mut server) = UnixStream::pair()?;
        let server_tx = server.try_clone()?;

        let server_thread = std::thread::spawn(move || {
            let mut registry_id = 0u32;
            let mut shell_id = 0u32;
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
                            // Pointer (1) | Keyboard (2) | Touch (4)
                            send_msg(&mut server, new_id, 0, &7u32.to_ne_bytes()).ok();
                        }
                    }
                } else if sender_id == shell_id && shell_id != 0 && opcode == 0 && payload.len() >= 4 {
                    let layer_id = u32_at(&payload, 0);
                    let mut cfg = Vec::new();
                    push_u32(&mut cfg, 1);
                    push_u32(&mut cfg, 200);
                    push_u32(&mut cfg, 100);
                    send_msg(&mut server, layer_id, 0, &cfg).ok();
                }
            }
        });

        let Ok(host) = Connection::from_socket(client) else {
            drop(server_tx);
            server_thread.join().unwrap();
            return Ok(None);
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
        let options = OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() };
        let mut layer = LayerSurface::new(display, namespace, placement, true, &options, None, false)
            .expect("layer surface");
        while (!layer.is_configured()
            || layer.state.pointer.is_none()
            || layer.state.keyboard.is_none()
            || layer.state.touch.is_none())
            && layer.is_live()
        {
            host_read_once(&host);
            let _ = layer.dispatch();
        }
        assert!(layer.is_configured());

        let surface_id = layer.surface.id().protocol_id();
        let pointer_id = layer.state.pointer.as_ref().expect("bound wl_pointer").id().protocol_id();
        let keyboard_id = layer.state.keyboard.as_ref().expect("bound wl_keyboard").id().protocol_id();
        let touch_id = layer.state.touch.as_ref().expect("bound wl_touch").id().protocol_id();

        Ok(Some(Self {
            host,
            server_tx,
            server_thread,
            layer,
            surface_id,
            pointer_id,
            keyboard_id,
            touch_id,
        }))
    }

    fn drain_input(&mut self) -> Vec<Input> {
        host_read_once(&self.host);
        self.layer.dispatch().input
    }

    fn finish(self) {
        let Self { host, server_tx, server_thread, layer, .. } = self;
        drop(layer);
        drop(host);
        drop(server_tx);
        server_thread.join().unwrap();
    }
}

/// Mirrors `OverlayCore::surface_input` / `native_button` routing into `Runtime`:
/// button presses and releases only dispatch when `rt.pointer()` holds a position.
fn deliver_to_runtime<S: 'static>(rt: &mut Runtime<S>, input: Input) {
    match input {
        Input::Focus(focused) => rt.window_focus(focused),
        Input::Move(x, y) => {
            let _ = rt.observe_pointer(x, y);
        }
        Input::Leave => rt.pointer_leave(),
        Input::Cancel => rt.cancel_pointer(),
        Input::Button(pressed) => {
            if let Some((x, y)) = rt.pointer() {
                if pressed {
                    rt.pointer_down(x, y);
                } else {
                    rt.pointer_up(x, y);
                }
            }
        }
        Input::Secondary(pressed) => {
            if let Some((x, y)) = rt.pointer() {
                if pressed {
                    rt.secondary_down(x, y);
                } else {
                    rt.secondary_up(x, y);
                }
            }
        }
        Input::ExtraButton(button, pressed) => {
            if let Some((x, y)) = rt.pointer() {
                if pressed {
                    rt.button_down(x, y, button);
                } else {
                    rt.button_up(x, y, button);
                }
            }
        }
        _ => {}
    }
}

#[test]
fn stationary_press_after_keyboard_leave_emits_move_before_button_press() -> std::io::Result<()> {
    let Some(mut h) = WireHarness::start("test-ptr-after-kbd-leave")? else {
        return Ok(());
    };

    // Enter at (10, 10), move to (140, 60), and change cursor so Over::Overlay updates and preserves pos.
    send_pointer_enter(&mut h.server_tx, h.pointer_id, 1, h.surface_id, 10, 10)?;
    send_pointer_motion(&mut h.server_tx, h.pointer_id, 10, 140, 60)?;
    assert_eq!(describe(&h.drain_input()), vec!["move(10,10)", "move(140,60)"]);
    h.layer.set_cursor(Cursor::Hidden);

    let cases = [
        (BTN_LEFT, "button(true)", "button(false)"),
        (BTN_RIGHT, "secondary(true)", "secondary(false)"),
        (BTN_MIDDLE, "extra(Middle,true)", "extra(Middle,false)"),
    ];
    let mut serial = 10u32;
    for (button, down_desc, up_desc) in cases {
        send_keyboard_enter(&mut h.server_tx, h.keyboard_id, serial, h.surface_id)?;
        serial += 1;
        assert_eq!(describe(&h.drain_input()), vec!["focus(true)"]);

        send_keyboard_leave(&mut h.server_tx, h.keyboard_id, serial, h.surface_id)?;
        serial += 1;
        send_pointer_button(&mut h.server_tx, h.pointer_id, serial, 100, button, PRESSED)?;
        serial += 1;
        send_pointer_button(&mut h.server_tx, h.pointer_id, serial, 120, button, RELEASED)?;
        serial += 1;

        assert_eq!(
            describe(&h.drain_input()),
            vec!["focus(false)", "move(140,60)", down_desc, up_desc],
            "stationary button {button:#x} after keyboard leave must emit Move(140, 60) before press only"
        );
    }

    h.finish();
    Ok(())
}

#[test]
fn touch_tap_does_not_overwrite_stationary_pointer_press_position() -> std::io::Result<()> {
    let Some(mut h) = WireHarness::start("test-ptr-vs-touch-pos")? else {
        return Ok(());
    };

    send_pointer_enter(&mut h.server_tx, h.pointer_id, 1, h.surface_id, 140, 60)?;
    assert_eq!(describe(&h.drain_input()), vec!["move(140,60)"]);

    // Touch tap overwrites State::last_pointer_local with (20, 25) and emits Leave on up.
    send_touch_down(&mut h.server_tx, h.touch_id, 2, 100, h.surface_id, 0, 20, 25)?;
    send_touch_up(&mut h.server_tx, h.touch_id, 3, 120, 0)?;
    assert_eq!(
        describe(&h.drain_input()),
        vec!["move(20,25)", "button(true)", "button(false)", "leave"]
    );

    // Stationary pointer button press must still re-emit wl_pointer's (140, 60), not touch's (20, 25).
    send_pointer_button(&mut h.server_tx, h.pointer_id, 4, 200, BTN_LEFT, PRESSED)?;
    send_pointer_button(&mut h.server_tx, h.pointer_id, 5, 220, BTN_LEFT, RELEASED)?;
    assert_eq!(
        describe(&h.drain_input()),
        vec!["move(140,60)", "button(true)", "button(false)"],
        "stationary pointer press must use Over::Overlay pos, never touch-overwritten last_pointer_local"
    );

    h.finish();
    Ok(())
}

#[test]
fn held_press_across_keyboard_leave_ignores_orphaned_release_and_allows_next_click() -> std::io::Result<()> {
    let Some(mut h) = WireHarness::start("test-ptr-blur-release")? else {
        return Ok(());
    };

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

    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Pointer enters, surface gets keyboard focus, and primary button is pressed and held.
    send_pointer_enter(&mut h.server_tx, h.pointer_id, 1, h.surface_id, 140, 60)?;
    send_keyboard_enter(&mut h.server_tx, h.keyboard_id, 2, h.surface_id)?;
    send_pointer_button(&mut h.server_tx, h.pointer_id, 3, 100, BTN_LEFT, PRESSED)?;
    for ev in h.drain_input() {
        deliver_to_runtime(&mut rt, ev);
    }
    rt.frame(0.0);
    assert!(rt.pressing(), "button press must be active before blur");
    assert!(rt.state.hovered, "pointer must hover button while focused");
    assert_eq!(rt.state.presses, 0);

    // 2. Keyboard leaves while the button is held: blur cancels the in-flight press and clears hover.
    send_keyboard_leave(&mut h.server_tx, h.keyboard_id, 4, h.surface_id)?;
    let blur = h.drain_input();
    assert_eq!(describe(&blur), vec!["focus(false)"]);
    for ev in blur {
        deliver_to_runtime(&mut rt, ev);
    }
    rt.frame(0.0);
    assert!(!rt.pressing(), "blur must cancel in-flight press");
    assert!(rt.pointer().is_none(), "blur must clear runtime pointer position");
    assert!(!rt.state.hovered, "blur must leave hover");
    assert_eq!(rt.state.presses, 0);
    let hover_events_after_blur = rt.state.hover_events.len();

    // 3. Releasing the orphaned button emits only Button(false) with no Move, keeps hover off, and does not click.
    send_pointer_button(&mut h.server_tx, h.pointer_id, 5, 140, BTN_LEFT, RELEASED)?;
    let release = h.drain_input();
    assert_eq!(
        describe(&release),
        vec!["button(false)"],
        "button release must never emit a preceding Move"
    );
    for ev in release {
        deliver_to_runtime(&mut rt, ev);
    }
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 0, "orphaned release must not fire on_press");
    assert!(!rt.pressing());
    assert!(rt.pointer().is_none(), "orphaned release must not restore pointer position");
    assert!(!rt.state.hovered, "hover must stay off while blurred");
    assert_eq!(
        rt.state.hover_events.len(),
        hover_events_after_blur,
        "orphaned release must not revive hover while blurred"
    );

    // 4. The next stationary press + release re-establishes pointer position and fires on_press.
    send_pointer_button(&mut h.server_tx, h.pointer_id, 6, 200, BTN_LEFT, PRESSED)?;
    send_pointer_button(&mut h.server_tx, h.pointer_id, 7, 220, BTN_LEFT, RELEASED)?;
    let click = h.drain_input();
    assert_eq!(describe(&click), vec!["move(140,60)", "button(true)", "button(false)"]);
    for ev in click {
        deliver_to_runtime(&mut rt, ev);
    }
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1, "stationary click after blur must fire on_press");

    h.finish();
    Ok(())
}
