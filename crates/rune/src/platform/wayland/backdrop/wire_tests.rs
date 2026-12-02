//! Wire-level tests for `SurfaceBlur` (`ext_background_effect_v1`) across overlay surface
//! release, driving `SurfaceBlur::sync_backdrop` at configure, `SurfaceBlur::sync_frame_materials`
//! at each presented frame, and `RuntimeCore::clear_wayland_backdrop` on hide against a strict
//! mock Wayland compositor.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use wayland_client::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::SurfaceBlur;
use super::super::region::{RegionRect, RegionSpec};
use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::layer_shell::{LayerSurface, SharedGlobalsHandle};
use crate::platform::wayland::wire_test_support::{
    host_read_once, push_str, push_u32, send_msg, u32_at,
};
use crate::{Color, Cx, El, Env, OverlayOptions, Runtime, SystemMaterial, WindowBackdrop, el};

const SURFACE_W: u32 = 364;
const SURFACE_H: u32 = 338;
const CARD_RECT: RegionRect = RegionRect { x: 32, y: 40, width: 300, height: 79 };

fn i32_at(buf: &[u8], offset: usize) -> i32 {
    i32::from_ne_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]])
}

fn str_at(buf: &[u8], offset: usize) -> Option<(String, usize)> {
    let len = u32_at(buf, offset) as usize;
    let start = offset + 4;
    let padded = (len + 3) & !3;
    if len == 0 || start + padded > buf.len() {
        return None;
    }
    let s = String::from_utf8_lossy(&buf[start..start + len - 1]).into_owned();
    Some((s, start + padded))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WireEvent {
    CreateRegion {
        region_id: u32,
    },
    GetBackgroundEffect {
        surface_id: u32,
        effect_id: u32,
    },
    SetBlurRegion {
        surface_id: u32,
        effect_id: u32,
        region_id: u32,
        rects: Option<Vec<RegionRect>>,
    },
    DestroyBackgroundEffect {
        surface_id: u32,
        effect_id: u32,
    },
    DestroySurface {
        surface_id: u32,
    },
    DestroyRegion {
        region_id: u32,
    },
}

#[derive(Default)]
struct WireState {
    events: Vec<WireEvent>,
    protocol_errors: Vec<String>,
}

#[derive(Default)]
struct WireRecorder {
    inner: Mutex<WireState>,
}

impl WireRecorder {
    fn push(&self, event: WireEvent) {
        self.inner.lock().unwrap().events.push(event);
    }

    fn error(&self, msg: impl Into<String>) {
        self.inner.lock().unwrap().protocol_errors.push(msg.into());
    }

    fn snapshot(&self) -> (Vec<WireEvent>, Vec<String>) {
        let guard = self.inner.lock().unwrap();
        (guard.events.clone(), guard.protocol_errors.clone())
    }
}

/// Spawns a strict mock Wayland compositor offering `wl_compositor`, `zwlr_layer_shell_v1`,
/// `wl_output`, and `ext_background_effect_manager_v1` with `initial_caps`, enforcing
/// `ext_background_effect_v1` and `wl_region` / `wl_surface` lifetime rules.
fn spawn_strict_blur_compositor(
    mut server: UnixStream,
    initial_caps: u32,
) -> (Arc<WireRecorder>, std::thread::JoinHandle<()>) {
    let rec = Arc::new(WireRecorder::default());
    let out = rec.clone();
    let handle = std::thread::spawn(move || {
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut shells = HashSet::<u32>::new();
        let mut layers = HashMap::<u32, u32>::new();
        let mut surfaces = HashSet::<u32>::new();
        let mut regions = HashMap::<u32, Vec<RegionRect>>::new();
        let mut ext_managers = HashSet::<u32>::new();
        let mut ext_effects = HashMap::<u32, u32>::new();
        let mut surface_to_effect = HashMap::<u32, u32>::new();
        let mut configure_serial = 1u32;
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
                let reg_id = u32_at(&payload, 0);
                registries.insert(reg_id);
                for (name, iface, ver) in [
                    (1u32, "wl_compositor", 6u32),
                    (2, "zwlr_layer_shell_v1", 4),
                    (5, "wl_output", 4),
                    (10, "ext_background_effect_manager_v1", 1),
                ] {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg_id, 0, &p).ok();
                }
            } else if sender_id == 1 && opcode == 0 && payload.len() >= 4 {
                let cb_id = u32_at(&payload, 0);
                send_msg(&mut server, cb_id, 0, &0u32.to_ne_bytes()).ok();
            } else if registries.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let Some((iface, after_str)) = str_at(&payload, 4) else {
                    continue;
                };
                let new_id_off = after_str + 4;
                if payload.len() < new_id_off + 4 {
                    continue;
                }
                let new_id = u32_at(&payload, new_id_off);
                match iface.as_str() {
                    "wl_compositor" => {
                        compositors.insert(new_id);
                    }
                    "zwlr_layer_shell_v1" => {
                        shells.insert(new_id);
                    }
                    "ext_background_effect_manager_v1" => {
                        ext_managers.insert(new_id);
                        send_msg(&mut server, new_id, 0, &initial_caps.to_ne_bytes()).ok();
                    }
                    _ => {}
                }
            } else if compositors.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                surfaces.insert(u32_at(&payload, 0));
            } else if compositors.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                let region_id = u32_at(&payload, 0);
                if regions.insert(region_id, Vec::new()).is_some() {
                    out.error(format!("duplicate wl_region id {region_id}"));
                }
                out.push(WireEvent::CreateRegion { region_id });
            } else if regions.contains_key(&sender_id) && opcode == 0 {
                regions.remove(&sender_id);
                out.push(WireEvent::DestroyRegion { region_id: sender_id });
            } else if regions.contains_key(&sender_id) && opcode == 1 && payload.len() >= 16 {
                let rect = RegionRect {
                    x: i32_at(&payload, 0),
                    y: i32_at(&payload, 4),
                    width: i32_at(&payload, 8),
                    height: i32_at(&payload, 12),
                };
                regions.get_mut(&sender_id).unwrap().push(rect);
            } else if shells.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let layer_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                layers.insert(layer_id, surface_id);
                let mut cfg = Vec::new();
                push_u32(&mut cfg, configure_serial);
                configure_serial += 1;
                push_u32(&mut cfg, SURFACE_W);
                push_u32(&mut cfg, SURFACE_H);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if shells.contains(&sender_id) && opcode == 1 {
                shells.remove(&sender_id);
            } else if layers.contains_key(&sender_id) && opcode == 7 {
                layers.remove(&sender_id);
            } else if ext_managers.contains(&sender_id) && opcode == 0 {
                ext_managers.remove(&sender_id);
            } else if ext_managers.contains(&sender_id) && opcode == 1 && payload.len() >= 8 {
                let effect_id = u32_at(&payload, 0);
                let surface_id = u32_at(&payload, 4);
                if !surfaces.contains(&surface_id) {
                    out.error(format!(
                        "get_background_effect({effect_id}) on unknown/destroyed wl_surface {surface_id}"
                    ));
                }
                if let Some(prev) = surface_to_effect.insert(surface_id, effect_id) {
                    out.error(format!(
                        "background_effect_exists on wl_surface {surface_id} (existing {prev}, new {effect_id})"
                    ));
                }
                ext_effects.insert(effect_id, surface_id);
                out.push(WireEvent::GetBackgroundEffect { surface_id, effect_id });
            } else if ext_effects.contains_key(&sender_id) && opcode == 0 {
                let surface_id = ext_effects.remove(&sender_id).unwrap();
                if !surfaces.contains(&surface_id) {
                    out.error(format!(
                        "ext_background_effect_surface_v1({sender_id}).destroy after wl_surface {surface_id} destroyed"
                    ));
                }
                surface_to_effect.remove(&surface_id);
                out.push(WireEvent::DestroyBackgroundEffect { surface_id, effect_id: sender_id });
            } else if ext_effects.contains_key(&sender_id) && opcode == 1 && payload.len() >= 4 {
                let surface_id = ext_effects[&sender_id];
                let region_id = u32_at(&payload, 0);
                if !surfaces.contains(&surface_id) {
                    out.error(format!(
                        "set_blur_region on destroyed wl_surface {surface_id} (effect {sender_id})"
                    ));
                }
                let rects = if region_id == 0 {
                    None
                } else if let Some(r) = regions.get(&region_id) {
                    Some(r.clone())
                } else {
                    out.error(format!(
                        "set_blur_region with unknown/destroyed wl_region {region_id} (effect {sender_id})"
                    ));
                    None
                };
                out.push(WireEvent::SetBlurRegion {
                    surface_id,
                    effect_id: sender_id,
                    region_id,
                    rects,
                });
            } else if surfaces.contains(&sender_id) && opcode == 0 {
                if let Some(effect_id) = surface_to_effect.get(&sender_id) {
                    out.error(format!(
                        "wl_surface {sender_id} destroyed while ext_background_effect_surface_v1 {effect_id} still alive"
                    ));
                }
                surfaces.remove(&sender_id);
                out.push(WireEvent::DestroySurface { surface_id: sender_id });
            }
        }

        if !regions.is_empty() {
            out.error(format!("leaked wl_region ids at disconnect: {:?}", regions.keys().collect::<Vec<_>>()));
        }
        if !ext_effects.is_empty() {
            out.error(format!(
                "leaked ext_background_effect_surface_v1 ids at disconnect: {:?}",
                ext_effects.keys().collect::<Vec<_>>()
            ));
        }
    });
    (rec, handle)
}

#[derive(Clone, Copy)]
struct CardState {
    mounted: bool,
    opacity: f32,
}

fn card_view(s: &CardState, _: &mut Cx<CardState>) -> El {
    let mut root = el().w_full().h_full();
    if s.mounted {
        root = root.child(
            el().key("card")
                .absolute(CARD_RECT.x as f32, CARD_RECT.y as f32)
                .size(CARD_RECT.width as f32, CARD_RECT.height as f32)
                .opacity(s.opacity)
                .fill(Color::BLACK.alpha(0.5))
                .system_material(SystemMaterial::Popover),
        );
    }
    root
}

struct ShownSurface {
    // Dropped strictly before `layer`, matching `overlay::Live`.
    blur: SurfaceBlur,
    layer: LayerSurface,
    surface_id: u32,
}

struct OverlayWireHarness {
    // Field drop order is critical on panic unwind: `wayland_globals` must drop strictly before
    // `host` closes the `wl_display` connection, and `host` must close the socket before
    // `server_thread` is joined.
    wayland_globals: Option<SharedGlobalsHandle>,
    host: Option<Connection>,
    display: RawDisplayHandle,
    rt: Runtime<CardState>,
    rec: Arc<WireRecorder>,
    server_thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for OverlayWireHarness {
    fn drop(&mut self) {
        self.wayland_globals = None;
        self.host = None;
        if let Some(handle) = self.server_thread.take() {
            handle.join().ok();
        }
    }
}

impl OverlayWireHarness {
    fn new() -> std::io::Result<Option<Self>> {
        let (client, server) = UnixStream::pair()?;
        let (rec, server_thread) = spawn_strict_blur_compositor(server, 1);
        let Ok(host) = Connection::from_socket(client) else {
            server_thread.join().ok();
            return Ok(None);
        };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));
        let rt = Runtime::new(
            CardState { mounted: true, opacity: 1.0 },
            card_view,
            (SURFACE_W as f32, SURFACE_H as f32),
            Env::new(true, 1.0),
        );
        Ok(Some(Self {
            wayland_globals: None,
            host: Some(host),
            display,
            rt,
            rec,
            server_thread: Some(server_thread),
        }))
    }

    fn host(&self) -> &Connection {
        self.host.as_ref().expect("host connection still live")
    }

    /// Mirrors `OverlayCore` show + configure + `sync_window_backdrop`.
    fn show_and_configure(&mut self) -> ShownSurface {
        let placement = Placement {
            size: (SURFACE_W as f32, SURFACE_H as f32),
            edge: ScreenEdge::Top,
            margin: 0.0,
            align: Align::Start,
            inset: 0.0,
        };
        let options = OverlayOptions::default();
        let mut layer = LayerSurface::new(
            self.display,
            "material-overlay",
            placement,
            false,
            &options,
            Some(5),
            false,
        )
        .expect("layer surface created");
        while !layer.is_configured() && layer.is_live() {
            host_read_once(self.host());
            let _ = layer.dispatch();
        }
        assert!(layer.is_configured(), "layer surface must configure");
        if self.wayland_globals.is_none() {
            self.wayland_globals = Some(layer.globals_handle());
        }
        let (raw_display, raw_window) = layer.raw_handles();
        let mut blur =
            SurfaceBlur::from_raw_handles(raw_display, raw_window).expect("surface blur");
        let surface_id = blur.surface.as_ref().expect("live wl_surface").id().protocol_id();
        let outcome = blur.sync_backdrop(
            WindowBackdrop::None,
            true,
            Some(wgpu::CompositeAlphaMode::PreMultiplied),
            false,
            RegionSpec::from_surface((SURFACE_W, SURFACE_H), 1.0, 0.0),
            self.rt.core().paint.wayland_material_blurs(),
            self.rt.core().paint.has_materials(),
            1.0,
            true,
            false,
        );
        self.rt.core_mut().set_window_backdrop(outcome.active);
        self.rt.core_mut().set_window_backdrop_supported_mask(outcome.supported_mask);
        self.rt.core_mut().set_wayland_blur_materials(outcome.material_blur_enabled);
        assert!(outcome.material_blur_enabled, "compositor offers blur, so material blur must enable");
        self.host().roundtrip().unwrap();
        ShownSurface { blur, layer, surface_id }
    }

    /// Mirrors one presented overlay frame (`Runtime::frame` + pre-present `sync_frame_materials`).
    fn present_frame(&mut self, shown: &mut ShownSurface, time: f64) {
        self.rt.frame(time);
        shown.blur.sync_frame_materials(
            WindowBackdrop::None,
            true,
            Some(wgpu::CompositeAlphaMode::PreMultiplied),
            false,
            (SURFACE_W, SURFACE_H),
            1.0,
            self.rt.core().paint.wayland_material_blurs(),
            self.rt.core().paint.has_materials(),
            true,
        );
        self.host().roundtrip().unwrap();
    }

    /// Mirrors `OverlayHandle::hide`: releases `SurfaceBlur` then `LayerSurface`, and calls
    /// `RuntimeCore::clear_wayland_backdrop`.
    fn hide(&mut self, shown: ShownSurface) {
        let ShownSurface { blur, layer, .. } = shown;
        drop(blur);
        drop(layer);
        self.rt.core_mut().clear_wayland_backdrop();
        self.host().roundtrip().unwrap();
    }

    fn events_for_surface(&self, surface_id: u32) -> Vec<WireEvent> {
        let (events, errors) = self.rec.snapshot();
        assert!(errors.is_empty(), "strict compositor protocol errors: {errors:?}");
        events
            .into_iter()
            .filter(|e| match *e {
                WireEvent::GetBackgroundEffect { surface_id: sid, .. }
                | WireEvent::SetBlurRegion { surface_id: sid, .. }
                | WireEvent::DestroyBackgroundEffect { surface_id: sid, .. }
                | WireEvent::DestroySurface { surface_id: sid } => sid == surface_id,
                WireEvent::CreateRegion { .. } | WireEvent::DestroyRegion { .. } => false,
            })
            .collect()
    }

    fn all_events(&self) -> Vec<WireEvent> {
        let (events, errors) = self.rec.snapshot();
        assert!(errors.is_empty(), "strict compositor protocol errors: {errors:?}");
        events
    }

    fn finish(mut self) -> Vec<WireEvent> {
        self.wayland_globals = None;
        self.host = None;
        if let Some(handle) = self.server_thread.take() {
            handle.join().unwrap();
        }
        let (events, errors) = self.rec.snapshot();
        assert!(errors.is_empty(), "strict compositor protocol errors: {errors:?}");
        events
    }
}

/// Common prelude shared by all three cases: show the card with `SystemMaterial::Popover`,
/// present it at full opacity, fade it to `opacity(0.0)`, and hide (releasing the surface).
fn show_fade_out_and_hide(h: &mut OverlayWireHarness) -> u32 {
    let mut s1 = h.show_and_configure();
    let s1_id = s1.surface_id;
    assert!(
        h.events_for_surface(s1_id).is_empty(),
        "surface 1 must not create background effect before its first frame"
    );

    // Frame 1: card at full opacity -> one get_background_effect + one wl_region with CARD_RECT.
    h.present_frame(&mut s1, 0.0);
    let after_f1 = h.events_for_surface(s1_id);
    assert_eq!(
        after_f1.iter().filter(|e| matches!(e, WireEvent::GetBackgroundEffect { .. })).count(),
        1,
        "surface 1 must send exactly one get_background_effect on frame 1: {after_f1:?}"
    );
    assert!(
        matches!(
            after_f1.last(),
            Some(WireEvent::SetBlurRegion { rects: Some(rects), .. }) if rects.as_slice() == [CARD_RECT]
        ),
        "surface 1 frame 1 must set card rect blur region: {after_f1:?}"
    );

    // Frame 2: card faded to opacity(0.0) -> explicit empty wl_region, no second get_background_effect.
    h.rt.update(|s, tx| {
        s.opacity = 0.0;
        tx.instant();
    });
    h.present_frame(&mut s1, 0.016);
    assert!(
        h.rt.core().paint.has_materials() && h.rt.core().paint.wayland_material_blurs().is_empty()
    );
    let after_fade = h.events_for_surface(s1_id);
    assert_eq!(
        after_fade.iter().filter(|e| matches!(e, WireEvent::GetBackgroundEffect { .. })).count(),
        1,
        "fading to opacity 0 must reuse existing background effect: {after_fade:?}"
    );
    assert!(
        matches!(
            after_fade.last(),
            Some(WireEvent::SetBlurRegion { region_id, rects: Some(rects), .. })
                if *region_id != 0 && rects.is_empty()
        ),
        "opacity 0 frame must set an explicit empty wl_region: {after_fade:?}"
    );

    // Hide releases the surface and clears Wayland backdrop state.
    h.hide(s1);
    assert!(
        !h.rt.core().paint.has_materials() && h.rt.core().paint.wayland_material_blurs().is_empty(),
        "clear_wayland_backdrop on hide must clear released surface material state"
    );
    let after_hide = h.events_for_surface(s1_id);
    let destroy_effect = after_hide
        .iter()
        .position(|e| matches!(e, WireEvent::DestroyBackgroundEffect { .. }))
        .expect("surface 1 background effect destroyed on hide");
    let destroy_surface = after_hide
        .iter()
        .position(|e| matches!(e, WireEvent::DestroySurface { .. }))
        .expect("surface 1 wl_surface destroyed on hide");
    assert!(
        destroy_effect < destroy_surface,
        "background effect must be destroyed strictly before wl_surface"
    );
    s1_id
}

#[test]
fn hide_then_drop_material_sends_no_background_effect_on_next_surface() -> std::io::Result<()> {
    let Some(mut h) = OverlayWireHarness::new()? else {
        return Ok(());
    };
    let s1_id = show_fade_out_and_hide(&mut h);

    // Case 1: the view drops the material, then show.
    h.rt.update(|s, tx| {
        s.mounted = false;
        tx.instant();
    });
    let mut s2 = h.show_and_configure();
    let s2_id = s2.surface_id;
    assert_ne!(s1_id, s2_id);
    assert!(
        h.events_for_surface(s2_id).is_empty(),
        "new surface must receive no get_background_effect at configure after material was dropped"
    );

    h.present_frame(&mut s2, 0.032);
    assert!(!h.rt.core().paint.has_materials());
    assert!(
        h.events_for_surface(s2_id).is_empty(),
        "new surface must receive no get_background_effect after its first frame either"
    );

    h.hide(s2);
    let _ = h.finish();
    Ok(())
}

#[test]
fn hide_then_restore_opacity_sends_single_effect_and_region_on_first_frame_only() -> std::io::Result<()> {
    let Some(mut h) = OverlayWireHarness::new()? else {
        return Ok(());
    };
    let s1_id = show_fade_out_and_hide(&mut h);

    // Case 2: the card fades back to full opacity, then show.
    h.rt.update(|s, tx| {
        s.opacity = 1.0;
        tx.instant();
    });
    let mut s2 = h.show_and_configure();
    let s2_id = s2.surface_id;
    assert_ne!(s1_id, s2_id);
    assert!(
        h.events_for_surface(s2_id).is_empty(),
        "new surface must not receive get_background_effect or set_blur_region before its first frame"
    );

    // First frame sends exactly one get_background_effect and one wl_region holding CARD_RECT.
    let before_f1 = h.all_events().len();
    h.present_frame(&mut s2, 0.032);
    let f1_delta = &h.all_events()[before_f1..];
    let created_regions: Vec<u32> = f1_delta
        .iter()
        .filter_map(|e| match *e {
            WireEvent::CreateRegion { region_id } => Some(region_id),
            _ => None,
        })
        .collect();
    let destroyed_regions: Vec<u32> = f1_delta
        .iter()
        .filter_map(|e| match *e {
            WireEvent::DestroyRegion { region_id } => Some(region_id),
            _ => None,
        })
        .collect();
    let s2_events = h.events_for_surface(s2_id);
    let gets: Vec<_> = s2_events
        .iter()
        .filter(|e| matches!(e, WireEvent::GetBackgroundEffect { .. }))
        .collect();
    let sets: Vec<_> = s2_events
        .iter()
        .filter(|e| matches!(e, WireEvent::SetBlurRegion { .. }))
        .collect();
    assert_eq!(gets.len(), 1, "expected exactly one get_background_effect on frame 1: {s2_events:?}");
    assert_eq!(sets.len(), 1, "expected exactly one set_blur_region on frame 1: {s2_events:?}");
    let blur_region_id = match sets[0] {
        WireEvent::SetBlurRegion { region_id, rects, .. } => {
            assert_ne!(*region_id, 0, "must pass an explicit wl_region, not NULL");
            assert_eq!(
                rects.as_deref(),
                Some(&[CARD_RECT][..]),
                "wl_region must hold the card's exact rect"
            );
            *region_id
        }
        _ => unreachable!(),
    };
    assert_eq!(
        created_regions,
        vec![blur_region_id],
        "expected exactly one wl_region created on frame 1: {f1_delta:?}"
    );
    assert_eq!(
        destroyed_regions,
        vec![blur_region_id],
        "expected that wl_region destroyed on frame 1: {f1_delta:?}"
    );

    // Steady second frame must send no duplicate get_background_effect or set_blur_region.
    let before_f2 = h.all_events().len();
    h.present_frame(&mut s2, 0.048);
    assert!(
        h.all_events()[before_f2..].is_empty(),
        "steady second frame must send zero extra blur requests"
    );

    h.hide(s2);
    let _ = h.finish();
    Ok(())
}

#[test]
fn hidden_commit_then_drop_material_sends_no_background_effect_at_configure() -> std::io::Result<()> {
    let Some(mut h) = OverlayWireHarness::new()? else {
        return Ok(());
    };
    let s1_id = show_fade_out_and_hide(&mut h);

    // Case 3: while hidden, a build records the material (a hidden commit), then an update takes
    // the card away before show.
    h.rt.update(|s, tx| {
        s.opacity = 1.0;
        tx.instant();
    });
    h.rt.frame(0.032);
    assert!(
        h.rt.core().paint.has_materials() && h.rt.core().paint.wayland_material_blurs().is_empty(),
        "hidden commit must record has_materials while blur materials are off"
    );

    h.rt.update(|s, tx| {
        s.mounted = false;
        tx.instant();
    });
    assert!(
        h.rt.core().paint.has_materials(),
        "paint state still carries hidden commit's has_materials entering show"
    );

    // Configure sync must ignore pre-frame-1 materials -> no get_background_effect at configure.
    let mut s2 = h.show_and_configure();
    let s2_id = s2.surface_id;
    assert_ne!(s1_id, s2_id);
    assert!(
        h.events_for_surface(s2_id).is_empty(),
        "new surface must receive no get_background_effect at configure after hidden commit"
    );

    // Frame 1 rebuilds without the card -> still no get_background_effect.
    h.present_frame(&mut s2, 0.048);
    assert!(!h.rt.core().paint.has_materials());
    assert!(
        h.events_for_surface(s2_id).is_empty(),
        "new surface must receive no get_background_effect after frame 1 without material"
    );

    h.hide(s2);
    let _ = h.finish();
    Ok(())
}
