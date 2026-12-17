//! Unit and Unix-socket-pair mock-compositor wire tests for Phase 1b Wayland `xdg_popup`
//! `PopupSurface` attachment, strict drop-before-`wl_surface`-destroy ordering, reverse
//! creation-order shutdown for ungrabbed children of grabbed parents, CSD `set_parent_size`
//! translation, and `wp_viewport` / `wp_fractional_scale_v1` safety.

use super::positioner::{
    ParentGeometry, PopupBufferLayout, XdgPositionerParams, compute_popup_buffer_layout,
    wayland_shadow_insets_i32,
};
use crate::popup::{PopupAnchorRect, PopupFallbackReason, PopupPlacement};

#[test]
fn parent_geometry_preserves_content_and_translates_csd_set_parent_size() {
    // sctk-adwaita style headerbar (35pt top) + 1pt left/right/bottom border.
    let csd = ParentGeometry::from_raw_with_content(-1, -35, 802, 636, 800, 600);
    assert_eq!(csd.window_geometry_size(), (802, 636));
    assert_eq!(csd.content_size(), (800, 600));
    assert_eq!(csd.frame_insets(), (2, 36));

    // Caller supplies current content size -> wire set_parent_size receives full CSD window geometry.
    let placement = PopupPlacement::below(
        PopupAnchorRect::new(20.0, 12.0, 100.0, 28.0),
        (180.0, 120.0),
        4.0,
    )
    .parent_size(800.0, 600.0);
    let p_cur = XdgPositionerParams::from_placement(&placement, 1.0, 5, Some(csd)).expect("valid");
    assert_eq!(p_cur.parent_content_size, Some((800, 600)));
    assert_eq!(p_cur.parent_size, Some((802, 636)));

    // Future resized content size preserves CSD header/border insets accurately.
    let resized = placement.parent_size(960.0, 720.0);
    let p_res = XdgPositionerParams::from_placement(&resized, 1.0, 5, Some(csd)).expect("valid");
    assert_eq!(p_res.parent_content_size, Some((960, 720)));
    assert_eq!(p_res.parent_size, Some((962, 756)));

    // `from_raw` derives at least the negative origin's header/left inset when inner size is absent.
    let header_only = ParentGeometry::from_raw(0, -35, 800, 635);
    assert_eq!(header_only.content_size(), (800, 600));
    assert_eq!(
        header_only.content_to_window_geometry_size(800, 600),
        (800, 635)
    );

    // Zero-origin SSD / nested popup adds zero insets.
    let ssd = ParentGeometry::zero_origin(400, 300);
    assert_eq!(ssd.frame_insets(), (0, 0));
    assert_eq!(ssd.content_to_window_geometry_size(400, 300), (400, 300));

    // xdg_shell v2 omits both parent_size and parent_content_size.
    let v2 = XdgPositionerParams::from_placement(&placement, 1.0, 2, Some(csd)).expect("v2");
    assert_eq!(v2.parent_size, None);
    assert_eq!(v2.parent_content_size, None);
}

#[test]
fn compute_popup_buffer_layout_enforces_exact_scale_and_rejects_unsafe_fractional() {
    // Integer scale without wp_viewporter uses exact integer multiple + set_buffer_scale.
    assert_eq!(
        compute_popup_buffer_layout(180.0, 120.0, 2.0, None, false, 6, 8192, 0),
        Ok(PopupBufferLayout {
            logical_width: 180,
            logical_height: 120,
            shadow_insets: 0,
            buffer_width: 360,
            buffer_height: 240,
            buffer_scale: 2,
            viewport_destination: None,
        })
    );

    // Fractional scale without wp_viewporter fails closed with UnsupportedFractionalScale.
    for frac in [1.25_f32, 1.5, 1.75] {
        assert_eq!(
            compute_popup_buffer_layout(180.0, 120.0, frac, None, false, 6, 8192, 0),
            Err(PopupFallbackReason::UnsupportedFractionalScale)
        );
    }

    // Integer scale > 1 on wl_surface v2 (no set_buffer_scale) without wp_viewporter fails closed.
    assert_eq!(
        compute_popup_buffer_layout(180.0, 120.0, 2.0, None, false, 2, 8192, 0),
        Err(PopupFallbackReason::UnsupportedFractionalScale)
    );

    // Integer buffer overflowing max_texture_dimension_2d without wp_viewporter fails closed so
    // buffer_dim == logical_dim * buffer_scale is never violated.
    assert_eq!(
        compute_popup_buffer_layout(5000.0, 100.0, 2.0, None, false, 6, 8192, 0),
        Err(PopupFallbackReason::InvalidPlacement)
    );

    // Fractional scale WITH wp_viewporter keeps set_buffer_scale(1) + set_destination(lw, lh),
    // and honors exact wp_fractional_scale_v1 120ths halfway-away-from-zero math.
    let s140 = (140.0_f64 / 120.0) as f32;
    assert_eq!(
        compute_popup_buffer_layout(101.0, 51.0, s140, Some(140), true, 6, 8192, 0),
        Ok(PopupBufferLayout {
            logical_width: 101,
            logical_height: 51,
            shadow_insets: 0,
            // (101 * 140 + 60) / 120 = 14200 / 120 = 118; (51 * 140 + 60) / 120 = 7200 / 120 = 60.
            buffer_width: 118,
            buffer_height: 60,
            buffer_scale: 1,
            viewport_destination: Some((101, 51)),
        })
    );

    // Clamping to max_dim IS safe when wp_viewport rescales to logical destination.
    assert_eq!(
        compute_popup_buffer_layout(5000.0, 100.0, 2.0, None, true, 6, 8192, 0),
        Ok(PopupBufferLayout {
            logical_width: 5000,
            logical_height: 100,
            shadow_insets: 0,
            buffer_width: 8192,
            buffer_height: 200,
            buffer_scale: 1,
            viewport_destination: Some((5000, 100)),
        })
    );

    // Non-positive or non-finite dimensions are rejected.
    assert_eq!(
        compute_popup_buffer_layout(0.0, 40.0, 1.0, None, true, 6, 8192, 0),
        Err(PopupFallbackReason::InvalidPlacement)
    );
    assert_eq!(
        compute_popup_buffer_layout(f32::NAN, 40.0, 1.0, None, true, 6, 8192, 0),
        Err(PopupFallbackReason::InvalidPlacement)
    );
}

#[test]
fn compute_popup_buffer_layout_expands_buffer_and_viewport_by_shadow_insets_while_keeping_logical_geometry() {
    assert_eq!(wayland_shadow_insets_i32(-4.0), 0);
    assert_eq!(wayland_shadow_insets_i32(f32::NAN), 0);
    assert_eq!(wayland_shadow_insets_i32(16.0), 16);
    assert_eq!(wayland_shadow_insets_i32(200.0), 128);

    // Integer 2x scale without wp_viewporter: logical geometry stays 200x100, surface is 232x132,
    // buffer is 464x264 at buffer_scale=2.
    assert_eq!(
        compute_popup_buffer_layout(200.0, 100.0, 2.0, None, false, 6, 8192, 16),
        Ok(PopupBufferLayout {
            logical_width: 200,
            logical_height: 100,
            shadow_insets: 16,
            buffer_width: 464,
            buffer_height: 264,
            buffer_scale: 2,
            viewport_destination: None,
        })
    );

    // Fractional 1.5x (180/120) WITH wp_viewporter: logical geometry stays 240x120,
    // wp_viewport.set_destination receives (272, 152), and buffer is (408, 228).
    assert_eq!(
        compute_popup_buffer_layout(240.0, 120.0, 1.5, Some(180), true, 6, 8192, 16),
        Ok(PopupBufferLayout {
            logical_width: 240,
            logical_height: 120,
            shadow_insets: 16,
            buffer_width: 408,
            buffer_height: 228,
            buffer_scale: 1,
            viewport_destination: Some((272, 152)),
        })
    );
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[path = "surface_mock.rs"]
mod surface_mock;

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[path = "surface_wire_tests.rs"]
mod surface_wire_tests;

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
mod shutdown_wire_tests {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use super::super::positioner::ParentGeometry;
    use super::super::wire::{
        RawOpenParams, WireGrabRequest, WirePopupKey, commit_configured, drain_events,
        open_raw_with_surface, shutdown,
    };
    use super::surface_mock::{
        ServerCmd, TestHost, TimelineEvent, WireOp, sample_rt, spawn_compositor, spy_factory,
        wait_for,
    };
    use crate::platform::wayland::wire_test_support::host_read_once;
    use crate::popup::{PopupAnchorRect, PopupFallbackReason, PopupId, PopupPlacement};

    #[test]
    #[allow(unsafe_code)]
    fn shutdown_and_destroy_drop_ungrabbed_child_before_grabbed_parent_and_surface_before_wl_surface()
    -> std::io::Result<()> {
        shutdown();
        let (client, server) = UnixStream::pair()?;
        let comp = spawn_compositor(server, false, false);
        let host = TestHost::new(client);
        let ptr = host.display_ptr;
        let parent_ptr = host.parent_ptr;

        let csd = ParentGeometry::from_raw_with_content(-1, -35, 802, 636, 800, 600);
        let placement = PopupPlacement::below(
            PopupAnchorRect::new(20.0, 20.0, 80.0, 24.0),
            (180.0, 120.0),
            4.0,
        )
        .parent_size(800.0, 600.0);

        // Surface creation failure cleans up wl_surface before any get_popup / grab / commit!
        let fail_key = WirePopupKey {
            host_id: 1,
            popup_id: PopupId::from_raw(99),
        };
        // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
        let fail_res = unsafe {
            open_raw_with_surface(
                host.display_handle(),
                RawOpenParams {
                    key: fail_key,
                    parent_xdg_surface: Some(parent_ptr),
                    parent_geometry: Some(csd),
                    parent_popup: None,
                    placement: &placement,
                    scale_factor: 1.0,
                    grab: Some(WireGrabRequest {
                        seat: 3,
                        serial: 1,
                        required: true,
                    }),
                    passive: false,
                    shadow_insets: 0.0,
                },
                Box::new(|_, _, _| Err(PopupFallbackReason::SurfaceCreationFailed)),
            )
        };
        assert_eq!(fail_res, Err(PopupFallbackReason::SurfaceCreationFailed));
        let fail_ops = wait_for(&comp.op_rx, |op| matches!(op, WireOp::DestroyWlSurface(_)));
        assert!(!fail_ops.iter().any(|op| matches!(
            op,
            WireOp::GetPopup { .. } | WireOp::Grab { .. } | WireOp::SurfaceCommit(_)
        )));

        // Open grabbed root popup; verify CSD-translated set_parent_size(802, 636) hits the wire.
        let root_key = WirePopupKey {
            host_id: 1,
            popup_id: PopupId::from_raw(1),
        };
        // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
        let root_open = unsafe {
            open_raw_with_surface(
                host.display_handle(),
                RawOpenParams {
                    key: root_key,
                    parent_xdg_surface: Some(parent_ptr),
                    parent_geometry: Some(csd),
                    parent_popup: None,
                    placement: &placement,
                    scale_factor: 2.0,
                    grab: Some(WireGrabRequest {
                        seat: 3,
                        serial: 10,
                        required: true,
                    }),
                    passive: false,
                    shadow_insets: 0.0,
                },
                spy_factory(Arc::clone(&comp.timeline), None),
            )
        }
        .expect("grabbed root");
        assert!(root_open.grab_attached);
        let root_ops = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
        assert!(root_ops.contains(&WireOp::PositionerParentSize(802, 636)));
        let (root_xdg, root_popup) = root_ops
            .iter()
            .find_map(|op| match *op {
                WireOp::GetPopup {
                    xdg_surface, popup, ..
                } => Some((xdg_surface, popup)),
                _ => None,
            })
            .expect("root get_popup");
        let root_wl = root_ops
            .iter()
            .find_map(|op| match *op {
                WireOp::SurfaceCommit(s) => Some(s),
                _ => None,
            })
            .expect("root wl");

        // Configure arrives, but BEFORE commit_configured the wire phase is Configured (not Mapped),
        // so opening a nested child MUST fail with ParentPopupNotMapped!
        comp.send(ServerCmd::ConfigurePopup {
            popup: root_popup,
            xdg_surface: root_xdg,
            x: 20,
            y: 80,
            w: 180,
            h: 120,
            serial: 41,
        });
        for _ in 0..8 {
            host_read_once(&host.conn);
            if !drain_events(ptr, 1).is_empty() {
                break;
            }
        }
        let child_key = WirePopupKey {
            host_id: 1,
            popup_id: PopupId::from_raw(2),
        };
        // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
        let pre_commit_child = unsafe {
            open_raw_with_surface(
                host.display_handle(),
                RawOpenParams {
                    key: child_key,
                    parent_xdg_surface: None,
                    parent_geometry: None,
                    parent_popup: Some(root_key.popup_id),
                    placement: &placement,
                    scale_factor: 2.0,
                    grab: None,
                    passive: false,
                    shadow_insets: 0.0,
                },
                spy_factory(Arc::clone(&comp.timeline), None),
            )
        };
        assert_eq!(
            pre_commit_child,
            Err(PopupFallbackReason::ParentPopupNotMapped)
        );

        // Commit buffer -> ack_configure + set_window_geometry + Mapped!
        let mut rt = sample_rt();
        commit_configured(ptr, root_key, 41, 180.0, 120.0, 2.0, rt.core_mut())
            .expect("commit root");
        let ack_ops = wait_for(
            &comp.op_rx,
            |op| matches!(op, WireOp::WindowGeometry { xdg_surface, .. } if *xdg_surface == root_xdg),
        );
        assert!(ack_ops.contains(&WireOp::AckConfigure {
            xdg_surface: root_xdg,
            serial: 41
        }));
        assert!(ack_ops.contains(&WireOp::WindowGeometry {
            xdg_surface: root_xdg,
            x: 0,
            y: 0,
            w: 180,
            h: 120
        }));

        // Open UNGRABBED nested child under GRABBED root.
        // SAFETY: socket-pair Wayland Connection and parent xdg_surface are live on this owning thread; shutdown() runs before drop.
        let child_open = unsafe {
            open_raw_with_surface(
                host.display_handle(),
                RawOpenParams {
                    key: child_key,
                    parent_xdg_surface: None,
                    parent_geometry: None,
                    parent_popup: Some(root_key.popup_id),
                    placement: &placement,
                    scale_factor: 2.0,
                    grab: None,
                    passive: false,
                    shadow_insets: 0.0,
                },
                spy_factory(Arc::clone(&comp.timeline), None),
            )
        }
        .expect("ungrabbed child of grabbed root");
        assert!(!child_open.grab_attached);
        let child_ops = wait_for(&comp.op_rx, |op| matches!(op, WireOp::SurfaceCommit(_)));
        let (child_xdg, child_popup) = child_ops
            .iter()
            .find_map(|op| match *op {
                WireOp::GetPopup {
                    xdg_surface, popup, ..
                } => Some((xdg_surface, popup)),
                _ => None,
            })
            .expect("child get_popup");
        let child_wl = child_ops
            .iter()
            .find_map(|op| match *op {
                WireOp::SurfaceCommit(s) => Some(s),
                _ => None,
            })
            .expect("child wl");

        // `shutdown()` (Drop for DisplayPopups) MUST destroy ungrabbed child BEFORE grabbed parent,
        // AND drop each popup's GPU surface strictly BEFORE its xdg_popup -> xdg_surface -> wl_surface!
        shutdown();
        let _ = wait_for(&comp.op_rx, |op| matches!(op, WireOp::DestroyWmBase(_)));

        let tl = comp.timeline.lock().unwrap().clone();
        let pos = |ev: TimelineEvent| {
            tl.iter()
                .position(|x| *x == ev)
                .unwrap_or_else(|| panic!("missing {ev:?}"))
        };
        let c_td = pos(TimelineEvent::SurfaceTeardown {
            surface_id: child_wl,
            display_dead: false,
        });
        let r_td = pos(TimelineEvent::SurfaceTeardown {
            surface_id: root_wl,
            display_dead: false,
        });
        let c_p = pos(TimelineEvent::Wire(WireOp::DestroyPopup(child_popup)));
        let c_x = pos(TimelineEvent::Wire(WireOp::DestroyXdgSurface(child_xdg)));
        let c_w = pos(TimelineEvent::Wire(WireOp::DestroyWlSurface(child_wl)));
        let r_p = pos(TimelineEvent::Wire(WireOp::DestroyPopup(root_popup)));
        let r_x = pos(TimelineEvent::Wire(WireOp::DestroyXdgSurface(root_xdg)));
        let r_w = pos(TimelineEvent::Wire(WireOp::DestroyWlSurface(root_wl)));
        assert!(
            c_td < r_td,
            "child surface teardown must precede parent surface teardown"
        );
        assert!(
            c_td < c_p && c_p < c_x && c_x < c_w,
            "child surface must drop before child proxy destroy"
        );
        assert!(
            r_td < r_p && r_p < r_x && r_x < r_w,
            "root surface must drop before root proxy destroy"
        );
        assert!(
            c_w < r_p,
            "ungrabbed child must destroy completely before grabbed parent on shutdown"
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
}
