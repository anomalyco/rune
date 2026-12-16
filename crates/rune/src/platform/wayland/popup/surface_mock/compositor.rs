//! Server-side Wayland request handling for the popup wire tests.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::{MockCompositor, ServerCmd, TimelineEvent, WireOp};
use crate::platform::wayland::wire_test_support::{
    push_str, push_u32, send_done, send_msg, u32_at,
};

fn i32_at(buf: &[u8], off: usize) -> i32 {
    i32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}
fn push_i32(buf: &mut Vec<u8>, v: i32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

pub(in super::super) fn spawn_compositor(
    mut server: UnixStream,
    with_viewporter: bool,
    with_fractional: bool,
) -> MockCompositor {
    let (op_tx, op_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<ServerCmd>();
    let timeline = Arc::new(Mutex::new(Vec::<TimelineEvent>::new()));
    let tl_thread = Arc::clone(&timeline);
    let violations = Arc::new(Mutex::new(Vec::<String>::new()));
    let viol_thread = Arc::clone(&violations);
    server
        .set_read_timeout(Some(Duration::from_millis(20)))
        .ok();

    let thread = std::thread::spawn(move || -> bool {
        let emit = |op: WireOp| {
            tl_thread
                .lock()
                .unwrap()
                .push(TimelineEvent::Wire(op.clone()));
            op_tx.send(op).ok();
        };
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut wm_bases = HashSet::<u32>::new();
        let mut seats = HashSet::<u32>::new();
        let mut viewporters = HashSet::<u32>::new();
        let mut frac_managers = HashSet::<u32>::new();
        let mut live_surfaces = HashSet::<u32>::new();
        let mut live_regions = HashSet::<u32>::new();
        let mut positioners = HashSet::<u32>::new();
        let mut xdg_to_wl = HashMap::<u32, u32>::new();
        let mut popup_to_xdg = HashMap::<u32, u32>::new();
        let mut popup_parent_xdg = HashMap::<u32, u32>::new();
        let mut viewport_to_wl = HashMap::<u32, u32>::new();
        let mut frac_to_wl = HashMap::<u32, u32>::new();
        let mut grab_stack = Vec::<u32>::new();
        let mut header = [0u8; 8];

        loop {
            let mut cmd_closed = false;
            loop {
                match cmd_rx.try_recv() {
                    Ok(cmd) => match cmd {
                        ServerCmd::ConfigurePopup {
                            popup,
                            xdg_surface,
                            x,
                            y,
                            w,
                            h,
                            serial,
                        } => {
                            let mut p = Vec::new();
                            push_i32(&mut p, x);
                            push_i32(&mut p, y);
                            push_i32(&mut p, w);
                            push_i32(&mut p, h);
                            send_msg(&mut server, popup, 0, &p).ok();
                            let mut s = Vec::new();
                            push_u32(&mut s, serial);
                            send_msg(&mut server, xdg_surface, 0, &s).ok();
                        }
                        ServerCmd::PopupDone { popup } => {
                            send_msg(&mut server, popup, 1, &[]).ok();
                        }
                        ServerCmd::FrameDone { callback } => {
                            send_done(&mut server, callback, 0).ok();
                        }
                        ServerCmd::PreferredFractionalScale { frac, scale_120 } => {
                            let mut p = Vec::new();
                            push_u32(&mut p, scale_120);
                            send_msg(&mut server, frac, 0, &p).ok();
                        }
                        ServerCmd::PreferredBufferScale { surface, factor } => {
                            let mut p = Vec::new();
                            push_i32(&mut p, factor);
                            send_msg(&mut server, surface, 2, &p).ok();
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        cmd_closed = true;
                        break;
                    }
                }
            }
            match server.read_exact(&mut header) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if cmd_closed {
                        return false;
                    }
                    continue;
                }
                Err(_) => return true,
            }
            let sender = u32_at(&header, 0);
            let w1 = u32_at(&header, 4);
            let (size, opcode) = ((w1 >> 16) as usize, (w1 & 0xffff) as u16);
            if size < 8 {
                return false;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                return true;
            }

            if sender == 1 && opcode == 1 && payload.len() >= 4 {
                let reg = u32_at(&payload, 0);
                registries.insert(reg);
                let mut globals = vec![
                    (1u32, "wl_compositor", 6u32),
                    (2, "xdg_wm_base", 5),
                    (3, "wl_seat", 5),
                ];
                if with_viewporter {
                    globals.push((4, "wp_viewporter", 1));
                }
                if with_fractional {
                    globals.push((5, "wp_fractional_scale_manager_v1", 1));
                }
                for (name, iface, ver) in globals {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg, 0, &p).ok();
                }
            } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
            } else if registries.contains(&sender) && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if payload.len() >= off + 4 {
                    let id = u32_at(&payload, off);
                    match name {
                        1 => {
                            compositors.insert(id);
                        }
                        2 => {
                            wm_bases.insert(id);
                        }
                        3 => {
                            seats.insert(id);
                            let mut p = Vec::new();
                            push_u32(&mut p, 3);
                            send_msg(&mut server, id, 0, &p).ok();
                        }
                        4 => {
                            viewporters.insert(id);
                        }
                        5 => {
                            frac_managers.insert(id);
                        }
                        _ => {}
                    }
                }
            } else if compositors.contains(&sender) {
                match opcode {
                    0 if payload.len() >= 4 => {
                        live_surfaces.insert(u32_at(&payload, 0));
                    }
                    1 if payload.len() >= 4 => {
                        let region = u32_at(&payload, 0);
                        live_regions.insert(region);
                        emit(WireOp::CreateRegion(region));
                    }
                    _ => {}
                }
            } else if live_regions.contains(&sender) {
                match opcode {
                    0 => {
                        live_regions.remove(&sender);
                        emit(WireOp::DestroyRegion(sender));
                    }
                    1 if payload.len() >= 16 => {
                        emit(WireOp::RegionAdd(sender));
                    }
                    _ => {}
                }
            } else if viewporters.contains(&sender) {
                match opcode {
                    0 => {
                        if !viewport_to_wl.is_empty() {
                            viol_thread
                                .lock()
                                .unwrap()
                                .push("viewporter destroyed before wp_viewport".into());
                        }
                        viewporters.remove(&sender);
                        emit(WireOp::DestroyViewporter(sender));
                    }
                    1 if payload.len() >= 8 => {
                        let (vp, surf) = (u32_at(&payload, 0), u32_at(&payload, 4));
                        viewport_to_wl.insert(vp, surf);
                        emit(WireOp::GetViewport {
                            viewport: vp,
                            surface: surf,
                        });
                    }
                    _ => {}
                }
            } else if frac_managers.contains(&sender) {
                match opcode {
                    0 => {
                        if !frac_to_wl.is_empty() {
                            viol_thread.lock().unwrap().push(
                                "fractional_manager destroyed before wp_fractional_scale_v1".into(),
                            );
                        }
                        frac_managers.remove(&sender);
                        emit(WireOp::DestroyFractionalManager(sender));
                    }
                    1 if payload.len() >= 8 => {
                        let (frac, surf) = (u32_at(&payload, 0), u32_at(&payload, 4));
                        frac_to_wl.insert(frac, surf);
                        emit(WireOp::GetFractionalScale {
                            frac,
                            surface: surf,
                        });
                    }
                    _ => {}
                }
            } else if viewport_to_wl.contains_key(&sender) {
                match opcode {
                    0 => {
                        viewport_to_wl.remove(&sender);
                        emit(WireOp::DestroyViewport(sender));
                    }
                    2 if payload.len() >= 8 => {
                        emit(WireOp::SetDestination {
                            viewport: sender,
                            w: i32_at(&payload, 0),
                            h: i32_at(&payload, 4),
                        });
                    }
                    _ => {}
                }
            } else if frac_to_wl.contains_key(&sender) && opcode == 0 {
                frac_to_wl.remove(&sender);
                emit(WireOp::DestroyFractionalScale(sender));
            } else if wm_bases.contains(&sender) {
                match opcode {
                    0 => {
                        emit(WireOp::DestroyWmBase(sender));
                    }
                    1 if payload.len() >= 4 => {
                        positioners.insert(u32_at(&payload, 0));
                    }
                    2 if payload.len() >= 8 => {
                        xdg_to_wl.insert(u32_at(&payload, 0), u32_at(&payload, 4));
                    }
                    _ => {}
                }
            } else if positioners.contains(&sender) && opcode == 8 && payload.len() >= 8 {
                emit(WireOp::PositionerParentSize(
                    i32_at(&payload, 0),
                    i32_at(&payload, 4),
                ));
            } else if xdg_to_wl.contains_key(&sender) {
                match opcode {
                    0 => {
                        if popup_to_xdg.values().any(|&x| x == sender) {
                            viol_thread
                                .lock()
                                .unwrap()
                                .push(format!("xdg_surface {sender} destroyed before xdg_popup"));
                        }
                        xdg_to_wl.remove(&sender);
                        emit(WireOp::DestroyXdgSurface(sender));
                    }
                    2 if payload.len() >= 12 => {
                        let (popup, parent) = (u32_at(&payload, 0), u32_at(&payload, 4));
                        popup_to_xdg.insert(popup, sender);
                        popup_parent_xdg.insert(popup, parent);
                        emit(WireOp::GetPopup {
                            xdg_surface: sender,
                            popup,
                            parent,
                        });
                    }
                    3 if payload.len() >= 16 => {
                        emit(WireOp::WindowGeometry {
                            xdg_surface: sender,
                            x: i32_at(&payload, 0),
                            y: i32_at(&payload, 4),
                            w: i32_at(&payload, 8),
                            h: i32_at(&payload, 12),
                        });
                    }
                    4 if payload.len() >= 4 => {
                        emit(WireOp::AckConfigure {
                            xdg_surface: sender,
                            serial: u32_at(&payload, 0),
                        });
                    }
                    _ => {}
                }
            } else if popup_to_xdg.contains_key(&sender) {
                match opcode {
                    0 => {
                        let own_xdg = popup_to_xdg[&sender];
                        if popup_parent_xdg
                            .iter()
                            .any(|(&c, &px)| c != sender && px == own_xdg)
                        {
                            viol_thread.lock().unwrap().push(format!(
                                "parent popup {sender} destroyed while child still alive"
                            ));
                        }
                        if grab_stack.contains(&sender) && grab_stack.last() != Some(&sender) {
                            viol_thread
                                .lock()
                                .unwrap()
                                .push(format!("not_the_topmost_popup on destroy({sender})"));
                        }
                        grab_stack.retain(|&p| p != sender);
                        popup_to_xdg.remove(&sender);
                        popup_parent_xdg.remove(&sender);
                        emit(WireOp::DestroyPopup(sender));
                    }
                    1 if payload.len() >= 8 => {
                        grab_stack.push(sender);
                        emit(WireOp::Grab { popup: sender });
                    }
                    _ => {}
                }
            } else if live_surfaces.contains(&sender) {
                match opcode {
                    0 => {
                        if xdg_to_wl.values().any(|&s| s == sender)
                            || viewport_to_wl.values().any(|&s| s == sender)
                            || frac_to_wl.values().any(|&s| s == sender)
                        {
                            viol_thread.lock().unwrap().push(format!(
                                "wl_surface {sender} destroyed before child role/viewport"
                            ));
                        }
                        live_surfaces.remove(&sender);
                        emit(WireOp::DestroyWlSurface(sender));
                    }
                    3 if payload.len() >= 4 => {
                        emit(WireOp::SurfaceFrame {
                            surface: sender,
                            callback: u32_at(&payload, 0),
                        });
                    }
                    5 if payload.len() >= 4 => {
                        let region = u32_at(&payload, 0);
                        if region != 0 && !live_regions.contains(&region) {
                            viol_thread.lock().unwrap().push(format!(
                                "set_input_region on surface {sender} with unknown/destroyed wl_region {region}"
                            ));
                        }
                        emit(WireOp::SetInputRegion {
                            surface: sender,
                            region,
                        });
                    }
                    6 => {
                        emit(WireOp::SurfaceCommit(sender));
                    }
                    8 if payload.len() >= 4 => {
                        emit(WireOp::SetBufferScale {
                            surface: sender,
                            scale: i32_at(&payload, 0),
                        });
                    }
                    _ => {}
                }
            }
        }
    });
    MockCompositor {
        op_rx,
        cmd_tx: Some(cmd_tx),
        timeline,
        violations,
        thread: Some(thread),
    }
}
