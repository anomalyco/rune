//! Mock-compositor wire tests for `popup_done`, mid-configure present failures, direct cascade
//! destroy, `mark_display_dead`, and `wp_viewporter` / `wp_fractional_scale_v1` scaling.

use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use super::super::positioner::PopupBufferLayout;
use super::super::wire::{
    RawOpenParams, WireGrabRequest, WirePopupEvent, WirePopupKey, commit_configured, destroy_popup,
    drain_events, effective_shadow_insets, mark_display_dead, open_raw_with_surface, present_frame,
    set_buffer_scale, shutdown,
};
use super::surface_mock::{
    ServerCmd, TestHost, TimelineEvent, WireOp, sample_rt, spawn_compositor, spy_factory, wait_for,
};
use crate::platform::wayland::wire_test_support::host_read_once;
use crate::popup::{PopupFallbackReason, PopupId, PopupPlacement, PresentOutcome};

#[test]
#[allow(unsafe_code)]
fn popup_done_present_failure_direct_cascade_and_mark_display_dead_ordering() -> std::io::Result<()>
{
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let comp = spawn_compositor(server, false, false);
    let host = TestHost::new(client);
    let ptr = host.display_ptr;
    let parent_ptr = host.parent_ptr;

    let placement = PopupPlacement::at_point(10.0, 10.0, (160.0, 90.0));
    let mut rt = sample_rt();

    // 1. Mid-configure present error sends NO ack_configure or window geometry, then drops
    //    PopupSurface strictly before proxy destroy.
    let k1 = WirePopupKey {
        host_id: 2,
        popup_id: PopupId::from_raw(1),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            host.display_handle(),
            RawOpenParams {
                key: k1,
                parent_xdg_surface: Some(parent_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.0,
                grab: None,
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(
                Arc::clone(&comp.timeline),
                Some(PopupFallbackReason::SurfaceCreationFailed),
            ),
        )
    }
    .expect("open k1");
    let ops1 = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    let (xdg1, pop1) = ops1
        .iter()
        .find_map(|o| match *o {
            WireOp::GetPopup {
                xdg_surface, popup, ..
            } => Some((xdg_surface, popup)),
            _ => None,
        })
        .unwrap();
    let wl1 = ops1
        .iter()
        .find_map(|o| match *o {
            WireOp::SurfaceCommit(s) => Some(s),
            _ => None,
        })
        .unwrap();
    comp.send(ServerCmd::ConfigurePopup {
        popup: pop1,
        xdg_surface: xdg1,
        x: 10,
        y: 10,
        w: 160,
        h: 90,
        serial: 5,
    });
    for _ in 0..8 {
        host_read_once(&host.conn);
        if !drain_events(ptr, 2).is_empty() {
            break;
        }
    }
    assert_eq!(
        commit_configured(ptr, k1, 5, 160.0, 90.0, 1.0, rt.core_mut()),
        Err(PopupFallbackReason::SurfaceCreationFailed)
    );
    destroy_popup(ptr, k1);
    let d1 = wait_for(&comp.op_rx, |op| *op == WireOp::DestroyWlSurface(wl1));
    assert!(!d1.iter().any(|op| matches!(
        op,
        WireOp::AckConfigure { .. } | WireOp::WindowGeometry { .. }
    )));

    // 2. popup_done marks wire phase Done (refusing further commits) and destroy drops surface first.
    let k2 = WirePopupKey {
        host_id: 2,
        popup_id: PopupId::from_raw(2),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            host.display_handle(),
            RawOpenParams {
                key: k2,
                parent_xdg_surface: Some(parent_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.0,
                grab: Some(WireGrabRequest {
                    seat: 3,
                    serial: 20,
                    required: true,
                }),
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp.timeline), None),
        )
    }
    .expect("open k2");
    let ops2 = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    let (xdg2, pop2) = ops2
        .iter()
        .find_map(|o| match *o {
            WireOp::GetPopup {
                xdg_surface, popup, ..
            } => Some((xdg_surface, popup)),
            _ => None,
        })
        .unwrap();
    let wl2 = ops2
        .iter()
        .find_map(|o| match *o {
            WireOp::SurfaceCommit(s) => Some(s),
            _ => None,
        })
        .unwrap();
    comp.send(ServerCmd::PopupDone { popup: pop2 });
    let mut saw_done = false;
    for _ in 0..8 {
        host_read_once(&host.conn);
        if drain_events(ptr, 2).contains(&WirePopupEvent::PopupDone { id: k2.popup_id }) {
            saw_done = true;
            break;
        }
    }
    assert!(saw_done);
    assert_eq!(
        commit_configured(ptr, k2, 6, 160.0, 90.0, 1.0, rt.core_mut()),
        Err(PopupFallbackReason::ParentPopupNotMapped)
    );
    destroy_popup(ptr, k2);
    let _ = wait_for(&comp.op_rx, |op| *op == WireOp::DestroyWlSurface(wl2));
    {
        let tl = comp.timeline.lock().unwrap();
        let td = tl
            .iter()
            .position(|e| {
                *e == TimelineEvent::SurfaceTeardown {
                    surface_id: wl2,
                    display_dead: false,
                }
            })
            .unwrap();
        let dp = tl
            .iter()
            .position(|e| *e == TimelineEvent::Wire(WireOp::DestroyPopup(pop2)))
            .unwrap();
        let dx = tl
            .iter()
            .position(|e| *e == TimelineEvent::Wire(WireOp::DestroyXdgSurface(xdg2)))
            .unwrap();
        let dw = tl
            .iter()
            .position(|e| *e == TimelineEvent::Wire(WireOp::DestroyWlSurface(wl2)))
            .unwrap();
        assert!(td < dp && dp < dx && dx < dw);
    }

    // 3. Direct destroy_popup(root) destroys ungrabbed child before grabbed parent!
    let kr = WirePopupKey {
        host_id: 2,
        popup_id: PopupId::from_raw(3),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            host.display_handle(),
            RawOpenParams {
                key: kr,
                parent_xdg_surface: Some(parent_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.0,
                grab: Some(WireGrabRequest {
                    seat: 3,
                    serial: 21,
                    required: true,
                }),
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp.timeline), None),
        )
    }
    .expect("open kr");
    let opsr = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    let (xdgr, popr) = opsr
        .iter()
        .find_map(|o| match *o {
            WireOp::GetPopup {
                xdg_surface, popup, ..
            } => Some((xdg_surface, popup)),
            _ => None,
        })
        .unwrap();
    let wlr = opsr
        .iter()
        .find_map(|o| match *o {
            WireOp::SurfaceCommit(s) => Some(s),
            _ => None,
        })
        .unwrap();
    comp.send(ServerCmd::ConfigurePopup {
        popup: popr,
        xdg_surface: xdgr,
        x: 0,
        y: 0,
        w: 160,
        h: 90,
        serial: 7,
    });
    for _ in 0..8 {
        host_read_once(&host.conn);
        if !drain_events(ptr, 2).is_empty() {
            break;
        }
    }
    commit_configured(ptr, kr, 7, 160.0, 90.0, 1.0, rt.core_mut()).expect("commit kr");
    let _ = wait_for(
        &comp.op_rx,
        |op| matches!(op, WireOp::WindowGeometry { xdg_surface, .. } if *xdg_surface == xdgr),
    );
    let kc = WirePopupKey {
        host_id: 2,
        popup_id: PopupId::from_raw(4),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            host.display_handle(),
            RawOpenParams {
                key: kc,
                parent_xdg_surface: None,
                parent_geometry: None,
                parent_popup: Some(kr.popup_id),
                placement: &placement,
                scale_factor: 1.0,
                grab: None,
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp.timeline), None),
        )
    }
    .expect("open kc");
    let opsc = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    let wlc = opsc
        .iter()
        .find_map(|o| match *o {
            WireOp::SurfaceCommit(s) => Some(s),
            _ => None,
        })
        .unwrap();
    destroy_popup(ptr, kr);
    let _ = wait_for(&comp.op_rx, |op| *op == WireOp::DestroyWlSurface(wlr));
    {
        let tl = comp.timeline.lock().unwrap();
        let tc = tl
            .iter()
            .position(|e| {
                *e == TimelineEvent::SurfaceTeardown {
                    surface_id: wlc,
                    display_dead: false,
                }
            })
            .unwrap();
        let dwc = tl
            .iter()
            .position(|e| *e == TimelineEvent::Wire(WireOp::DestroyWlSurface(wlc)))
            .unwrap();
        let dpr = tl
            .iter()
            .position(|e| *e == TimelineEvent::Wire(WireOp::DestroyPopup(popr)))
            .unwrap();
        assert!(tc < dwc && dwc < dpr);
    }

    // 4. mark_display_dead immediately abandons surfaces (display_dead = true) in reverse order
    //    with ZERO Wayland destroy requests sent on the wire.
    let kd = WirePopupKey {
        host_id: 2,
        popup_id: PopupId::from_raw(5),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            host.display_handle(),
            RawOpenParams {
                key: kd,
                parent_xdg_surface: Some(parent_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.0,
                grab: None,
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp.timeline), None),
        )
    }
    .expect("open kd");
    let opsd = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    let wld = opsd
        .iter()
        .find_map(|o| match *o {
            WireOp::SurfaceCommit(s) => Some(s),
            _ => None,
        })
        .unwrap();
    mark_display_dead(ptr);
    assert!(
        comp.timeline
            .lock()
            .unwrap()
            .contains(&TimelineEvent::SurfaceTeardown {
                surface_id: wld,
                display_dead: true
            })
    );
    shutdown();
    assert!(
        comp.op_rx.recv_timeout(Duration::from_millis(60)).is_err(),
        "no wire destroys after mark_display_dead"
    );
    assert!(
        comp.violations.lock().unwrap().is_empty(),
        "violations: {:?}",
        *comp.violations.lock().unwrap()
    );

    drop(host);
    comp.finish();
    Ok(())
}

#[test]
#[allow(unsafe_code)]
fn fractional_scale_rejected_without_viewporter_and_exact_with_viewporter() -> std::io::Result<()> {
    // Without wp_viewporter: 1.5x open fails closed with zero get_popup/grab/commit.
    shutdown();
    let (c1, s1) = UnixStream::pair()?;
    let comp1 = spawn_compositor(s1, false, false);
    let h1 = TestHost::new(c1);
    let p1 = h1.display_ptr;
    let xdg1_ptr = h1.parent_ptr;

    let placement = PopupPlacement::at_point(0.0, 0.0, (180.0, 120.0));
    let k_frac = WirePopupKey {
        host_id: 3,
        popup_id: PopupId::from_raw(1),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let res = unsafe {
        open_raw_with_surface(
            h1.display_handle(),
            RawOpenParams {
                key: k_frac,
                parent_xdg_surface: Some(xdg1_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.5,
                grab: Some(WireGrabRequest {
                    seat: 3,
                    serial: 1,
                    required: true,
                }),
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp1.timeline), None),
        )
    };
    assert_eq!(res, Err(PopupFallbackReason::UnsupportedFractionalScale));
    // Opening at 1.0x succeeds, then set_buffer_scale(1.5) fails closed.
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            h1.display_handle(),
            RawOpenParams {
                key: k_frac,
                parent_xdg_surface: Some(xdg1_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.0,
                grab: None,
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp1.timeline), None),
        )
    }
    .expect("1.0x ok");
    assert_eq!(
        set_buffer_scale(p1, k_frac, 1.5),
        Err(PopupFallbackReason::UnsupportedFractionalScale)
    );
    shutdown();
    let _ = wait_for(&comp1.op_rx, |op| matches!(op, WireOp::DestroyWmBase(_)));
    drop(h1);
    comp1.finish();

    // With wp_viewporter + wp_fractional_scale_manager_v1: set_buffer_scale(1) + set_destination,
    // exact 120ths buffer size, legacy preferred_buffer_scale ignored, clean teardown order.
    let (c2, s2) = UnixStream::pair()?;
    let comp2 = spawn_compositor(s2, true, true);
    let h2 = TestHost::new(c2);
    let p2 = h2.display_ptr;
    let xdg2_ptr = h2.parent_ptr;

    let k_vp = WirePopupKey {
        host_id: 4,
        popup_id: PopupId::from_raw(1),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            h2.display_handle(),
            RawOpenParams {
                key: k_vp,
                parent_xdg_surface: Some(xdg2_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.5,
                grab: None,
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp2.timeline), None),
        )
    }
    .expect("1.5x with viewporter");
    let ops = wait_for(&comp2.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    let (pxdg, ppop) = ops
        .iter()
        .find_map(|o| match *o {
            WireOp::GetPopup {
                xdg_surface, popup, ..
            } => Some((xdg_surface, popup)),
            _ => None,
        })
        .unwrap();
    let psurf = ops
        .iter()
        .find_map(|o| match *o {
            WireOp::SurfaceCommit(s) => Some(s),
            _ => None,
        })
        .unwrap();
    let vp_id = ops
        .iter()
        .find_map(|o| match *o {
            WireOp::GetViewport { viewport, surface } if surface == psurf => Some(viewport),
            _ => None,
        })
        .expect("wp_viewport");
    let frac_id = ops
        .iter()
        .find_map(|o| match *o {
            WireOp::GetFractionalScale { frac, surface } if surface == psurf => Some(frac),
            _ => None,
        })
        .expect("wp_fractional_scale_v1");
    assert!(ops.contains(&WireOp::SetBufferScale {
        surface: psurf,
        scale: 1
    }));

    // Legacy integer preferred_buffer_scale(2) is ignored; preferred_scale(150) => 1.25x is emitted.
    comp2.send(ServerCmd::PreferredBufferScale {
        surface: psurf,
        factor: 2,
    });
    comp2.send(ServerCmd::PreferredFractionalScale {
        frac: frac_id,
        scale_120: 150,
    });
    comp2.send(ServerCmd::ConfigurePopup {
        popup: ppop,
        xdg_surface: pxdg,
        x: 0,
        y: 0,
        w: 180,
        h: 120,
        serial: 88,
    });
    let mut evs = Vec::new();
    for _ in 0..10 {
        host_read_once(&h2.conn);
        evs.extend(drain_events(p2, 4));
        if evs
            .iter()
            .any(|e| matches!(e, WirePopupEvent::Configured { serial: 88, .. }))
        {
            break;
        }
    }
    assert!(!evs.contains(&WirePopupEvent::PreferredScale {
        id: k_vp.popup_id,
        scale_factor: 2.0
    }));
    assert!(evs.contains(&WirePopupEvent::PreferredFractionalScale {
        id: k_vp.popup_id,
        scale_factor: 1.25,
    }));

    let mut rt = sample_rt();
    assert_eq!(
        commit_configured(p2, k_vp, 88, 180.0, 120.0, 1.25, rt.core_mut()),
        Ok(PresentOutcome::Presented)
    );
    let dst_ops = wait_for(
        &comp2.op_rx,
        |op| matches!(op, WireOp::SurfaceFrame { surface, .. } if *surface == psurf),
    );
    assert!(dst_ops.contains(&WireOp::SetDestination {
        viewport: vp_id,
        w: 180,
        h: 120,
    }));
    let frame_cb = dst_ops
        .iter()
        .find_map(|op| match *op {
            WireOp::SurfaceFrame { surface, callback } if surface == psurf => Some(callback),
            _ => None,
        })
        .expect("wl_surface.frame callback");
    // While `wl_surface.frame` is unanswered, a second commit defers without stalling or calling WSI.
    assert_eq!(
        present_frame(p2, k_vp, 180.0, 120.0, 2.0, rt.core_mut()),
        Ok(PresentOutcome::DeferredForFrameCallback)
    );
    comp2.send(ServerCmd::FrameDone { callback: frame_cb });
    let mut saw_frame_ready = false;
    for _ in 0..10 {
        host_read_once(&h2.conn);
        if drain_events(p2, 4).contains(&WirePopupEvent::FrameReady { id: k_vp.popup_id }) {
            saw_frame_ready = true;
            break;
        }
    }
    assert!(
        saw_frame_ready,
        "wl_callback.done must emit WirePopupEvent::FrameReady"
    );
    // Passing legacy integer scale 2.0 still honors authoritative wp_fractional_scale_v1 (150 = 1.25x).
    assert_eq!(
        present_frame(p2, k_vp, 180.0, 120.0, 2.0, rt.core_mut()),
        Ok(PresentOutcome::Presented)
    );
    let _ = wait_for(
        &comp2.op_rx,
        |op| matches!(op, WireOp::SurfaceFrame { surface, .. } if *surface == psurf),
    );
    let presented_225_count = comp2
        .timeline
        .lock()
        .unwrap()
        .iter()
        .filter(|e| {
            matches!(
                e,
                TimelineEvent::SurfacePresented {
                    surface_id,
                    layout: PopupBufferLayout {
                        logical_width: 180,
                        logical_height: 120,
                        shadow_insets: 0,
                        buffer_width: 225,
                        buffer_height: 150,
                        buffer_scale: 1,
                        viewport_destination: Some((180, 120)),
                    },
                    instances,
                } if *surface_id == psurf && *instances > 0
            )
        })
        .count();
    assert_eq!(
        presented_225_count, 2,
        "both initial commit and post-FrameDone repaint must use authoritative 120ths scale (225x150)"
    );

    shutdown();
    let _ = wait_for(&comp2.op_rx, |op| matches!(op, WireOp::DestroyWmBase(_)));
    let tl = comp2.timeline.lock().unwrap().clone();
    let pos = |ev: TimelineEvent| {
        tl.iter()
            .position(|x| *x == ev)
            .unwrap_or_else(|| panic!("missing {ev:?}"))
    };
    let td = pos(TimelineEvent::SurfaceTeardown {
        surface_id: psurf,
        display_dead: false,
    });
    let df = pos(TimelineEvent::Wire(WireOp::DestroyFractionalScale(frac_id)));
    let dv = pos(TimelineEvent::Wire(WireOp::DestroyViewport(vp_id)));
    let dp = pos(TimelineEvent::Wire(WireOp::DestroyPopup(ppop)));
    let dx = pos(TimelineEvent::Wire(WireOp::DestroyXdgSurface(pxdg)));
    let dw = pos(TimelineEvent::Wire(WireOp::DestroyWlSurface(psurf)));
    assert!(td < df && df < dv && dv < dp && dp < dx && dx < dw);
    assert!(
        comp2.violations.lock().unwrap().is_empty(),
        "violations: {:?}",
        *comp2.violations.lock().unwrap()
    );

    drop(h2);
    comp2.finish();
    Ok(())
}

#[test]
#[allow(unsafe_code)]
fn passive_popup_attaches_and_destroys_empty_input_region_before_commit() -> std::io::Result<()> {
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let comp = spawn_compositor(server, false, false);
    let host = TestHost::new(client);
    let parent_ptr = host.parent_ptr;
    let placement = PopupPlacement::at_point(16.0, 24.0, (180.0, 90.0));

    // 1. Passive popup creates an empty wl_region, attaches it via set_input_region, and destroys
    //    the region strictly before the initial wl_surface.commit() with zero wl_region.add calls.
    let passive_key = WirePopupKey {
        host_id: 5,
        popup_id: PopupId::from_raw(1),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            host.display_handle(),
            RawOpenParams {
                key: passive_key,
                parent_xdg_surface: Some(parent_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.0,
                grab: None,
                passive: true,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp.timeline), None),
        )
    }
    .expect("open passive popup");

    let passive_ops = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    let passive_wl = passive_ops
        .iter()
        .find_map(|op| match *op {
            WireOp::SurfaceCommit(s) => Some(s),
            _ => None,
        })
        .expect("passive commit");
    let region_id = passive_ops
        .iter()
        .find_map(|op| match *op {
            WireOp::CreateRegion(id) => Some(id),
            _ => None,
        })
        .expect("passive popup must create empty wl_region");
    let create_idx = passive_ops
        .iter()
        .position(|op| *op == WireOp::CreateRegion(region_id))
        .expect("create_region");
    let set_idx = passive_ops
        .iter()
        .position(|op| {
            *op == WireOp::SetInputRegion {
                surface: passive_wl,
                region: region_id,
            }
        })
        .expect("set_input_region");
    let destroy_idx = passive_ops
        .iter()
        .position(|op| *op == WireOp::DestroyRegion(region_id))
        .expect("destroy_region");
    let commit_idx = passive_ops
        .iter()
        .position(|op| *op == WireOp::SurfaceCommit(passive_wl))
        .expect("commit");
    assert!(
        create_idx < set_idx && set_idx < destroy_idx && destroy_idx < commit_idx,
        "expected create_region < set_input_region < destroy_region < commit; ops={passive_ops:?}"
    );
    assert!(
        !passive_ops.contains(&WireOp::RegionAdd(region_id)),
        "passive input region must remain empty (zero wl_region.add requests)"
    );

    // 2. Non-passive interactive popup emits neither create_region nor set_input_region, keeping
    //    Wayland's default infinite input region.
    let active_key = WirePopupKey {
        host_id: 5,
        popup_id: PopupId::from_raw(2),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            host.display_handle(),
            RawOpenParams {
                key: active_key,
                parent_xdg_surface: Some(parent_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.0,
                grab: None,
                passive: false,
                shadow_insets: 0.0,
            },
            spy_factory(Arc::clone(&comp.timeline), None),
        )
    }
    .expect("open interactive popup");

    let active_ops = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    assert!(
        !active_ops
            .iter()
            .any(|op| matches!(op, WireOp::CreateRegion(_) | WireOp::SetInputRegion { .. })),
        "interactive popup must keep default Wayland input region; ops={active_ops:?}"
    );

    shutdown();
    let _ = wait_for(&comp.op_rx, |op| matches!(op, WireOp::DestroyWmBase(_)));
    assert!(
        comp.violations.lock().unwrap().is_empty(),
        "violations: {:?}",
        *comp.violations.lock().unwrap()
    );
    drop(host);
    comp.finish();
    Ok(())
}

#[test]
#[allow(unsafe_code)]
fn shadow_insets_sets_inset_window_geometry_and_expands_buffer_and_viewport() -> std::io::Result<()>
{
    shutdown();
    let (client, server) = UnixStream::pair()?;
    let comp = spawn_compositor(server, true, false);
    let host = TestHost::new(client);
    let ptr = host.display_ptr;
    let parent_ptr = host.parent_ptr;

    let placement = PopupPlacement::at_point(20.0, 30.0, (240.0, 120.0));
    let key = WirePopupKey {
        host_id: 6,
        popup_id: PopupId::from_raw(1),
    };
    // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
    let _ = unsafe {
        open_raw_with_surface(
            host.display_handle(),
            RawOpenParams {
                key,
                parent_xdg_surface: Some(parent_ptr),
                parent_geometry: None,
                parent_popup: None,
                placement: &placement,
                scale_factor: 1.5,
                grab: None,
                passive: true,
                shadow_insets: 16.0,
            },
            spy_factory(Arc::clone(&comp.timeline), None),
        )
    }
    .expect("open shadow-inset popup");
    assert_eq!(effective_shadow_insets(ptr, key), Some(16.0));

    let open_ops = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
    let (pxdg, ppop) = open_ops
        .iter()
        .find_map(|o| match *o {
            WireOp::GetPopup {
                xdg_surface, popup, ..
            } => Some((xdg_surface, popup)),
            _ => None,
        })
        .expect("get_popup");
    let psurf = open_ops
        .iter()
        .find_map(|o| match *o {
            WireOp::SurfaceCommit(s) => Some(s),
            _ => None,
        })
        .expect("commit");
    let vp_id = open_ops
        .iter()
        .find_map(|o| match *o {
            WireOp::GetViewport { viewport, surface } if surface == psurf => Some(viewport),
            _ => None,
        })
        .expect("wp_viewport");

    comp.send(ServerCmd::ConfigurePopup {
        popup: ppop,
        xdg_surface: pxdg,
        x: 20,
        y: 30,
        w: 240,
        h: 120,
        serial: 91,
    });
    for _ in 0..8 {
        host_read_once(&host.conn);
        if !drain_events(ptr, 6).is_empty() {
            break;
        }
    }

    let mut rt = sample_rt();
    assert_eq!(
        commit_configured(ptr, key, 91, 240.0, 120.0, 1.5, rt.core_mut()),
        Ok(PresentOutcome::Presented)
    );
    let commit_ops = wait_for(
        &comp.op_rx,
        |op| matches!(op, WireOp::SurfaceFrame { surface, .. } if *surface == psurf),
    );
    assert!(
        commit_ops.contains(&WireOp::WindowGeometry {
            xdg_surface: pxdg,
            x: 16,
            y: 16,
            w: 240,
            h: 120,
        }),
        "expected set_window_geometry(16, 16, 240, 120); ops={commit_ops:?}"
    );
    assert!(
        commit_ops.contains(&WireOp::SetDestination {
            viewport: vp_id,
            w: 272,
            h: 152,
        }),
        "expected wp_viewport.set_destination(272, 152); ops={commit_ops:?}"
    );
    let presented_expanded = comp.timeline.lock().unwrap().iter().any(|e| {
        matches!(
            e,
            TimelineEvent::SurfacePresented {
                surface_id,
                layout: PopupBufferLayout {
                    logical_width: 240,
                    logical_height: 120,
                    shadow_insets: 16,
                    buffer_width: 408,
                    buffer_height: 228,
                    buffer_scale: 1,
                    viewport_destination: Some((272, 152)),
                },
                ..
            } if *surface_id == psurf
        )
    });
    assert!(
        presented_expanded,
        "buffer must expand to (logical + 2*bleed) * scale = 408x228"
    );

    shutdown();
    let _ = wait_for(&comp.op_rx, |op| matches!(op, WireOp::DestroyWmBase(_)));
    assert!(
        comp.violations.lock().unwrap().is_empty(),
        "violations: {:?}",
        *comp.violations.lock().unwrap()
    );
    drop(host);
    comp.finish();
    Ok(())
}
