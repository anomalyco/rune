use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use rune_wayland::{Connection, Proxy};
use winit::raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};

use super::SurfaceBlur;
use super::region::{RegionRect, RegionSpec, build_blur_region_rects, build_elements_region};
use crate::el::Align;
use crate::overlay::{Placement, ScreenEdge};
use crate::platform::layer_shell::{LayerSurface, SharedGlobalsHandle};
use crate::platform::wayland::wire_test_support::{
    host_read_once, push_str, push_u32, send_msg, u32_at,
};
use crate::{Color, Cx, Env, OverlayOptions, Runtime, SystemMaterial, WindowBackdrop, el};

const SURFACE_SIZE: (u32, u32) = (364, 338);
const CARD_X: f32 = 32.0;
const CARD_Y: f32 = 40.0;
const CARD_W: f32 = 300.0;
const CARD_H: f32 = 79.0;
const CARD_RADIUS: f32 = 12.0;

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

#[derive(Clone, Copy)]
enum MockBlur {
    Ext { initial_caps: u32 },
    Kde,
}

type BlurRegionPayload = Option<(u32, Vec<RegionRect>)>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum WireEvent {
    ExtGetBackgroundEffect { effect_id: u32, surface_id: u32 },
    ExtSetBlurRegion { effect_id: u32, surface_id: u32, region: BlurRegionPayload },
    ExtDestroyEffect { effect_id: u32, surface_id: u32 },
    KdeCreate { blur_id: u32, surface_id: u32 },
    KdeSetRegion { blur_id: u32, surface_id: u32, region: BlurRegionPayload },
    KdeCommit { blur_id: u32, surface_id: u32 },
    KdeUnset { surface_id: u32 },
    KdeRelease { blur_id: u32, surface_id: u32 },
    DestroySurface { surface_id: u32 },
}

#[derive(Default)]
struct WireState {
    events: Vec<WireEvent>,
    violations: Vec<String>,
    ext_manager_binds: usize,
    ext_manager_destroys: usize,
    kde_manager_binds: usize,
}

impl WireState {
    fn ext_effects_for(&self, surface_id: u32) -> Vec<u32> {
        self.events.iter().filter_map(|e| match *e {
            WireEvent::ExtGetBackgroundEffect { effect_id, surface_id: s } if s == surface_id => Some(effect_id),
            _ => None,
        }).collect()
    }

    fn ext_region_sets_for(&self, surface_id: u32) -> Vec<(u32, BlurRegionPayload)> {
        self.events.iter().filter_map(|e| match e {
            WireEvent::ExtSetBlurRegion { effect_id, surface_id: s, region } if *s == surface_id => {
                Some((*effect_id, region.clone()))
            }
            _ => None,
        }).collect()
    }

    fn ext_destroys_for(&self, surface_id: u32) -> Vec<u32> {
        self.events.iter().filter_map(|e| match *e {
            WireEvent::ExtDestroyEffect { effect_id, surface_id: s } if s == surface_id => Some(effect_id),
            _ => None,
        }).collect()
    }

    #[cfg(feature = "kde-blur")]
    fn kde_creates_for(&self, surface_id: u32) -> Vec<u32> {
        self.events.iter().filter_map(|e| match *e {
            WireEvent::KdeCreate { blur_id, surface_id: s } if s == surface_id => Some(blur_id),
            _ => None,
        }).collect()
    }

    #[cfg(feature = "kde-blur")]
    fn kde_region_sets_for(&self, surface_id: u32) -> Vec<(u32, BlurRegionPayload)> {
        self.events.iter().filter_map(|e| match e {
            WireEvent::KdeSetRegion { blur_id, surface_id: s, region } if *s == surface_id => {
                Some((*blur_id, region.clone()))
            }
            _ => None,
        }).collect()
    }

    #[cfg(feature = "kde-blur")]
    fn kde_commits_for(&self, surface_id: u32) -> Vec<u32> {
        self.events.iter().filter_map(|e| match *e {
            WireEvent::KdeCommit { blur_id, surface_id: s } if s == surface_id => Some(blur_id),
            _ => None,
        }).collect()
    }

    #[cfg(feature = "kde-blur")]
    fn kde_unsets_for(&self, surface_id: u32) -> usize {
        self.events.iter().filter(|e| matches!(e, WireEvent::KdeUnset { surface_id: s } if *s == surface_id)).count()
    }

    #[cfg(feature = "kde-blur")]
    fn kde_releases_for(&self, surface_id: u32) -> Vec<u32> {
        self.events.iter().filter_map(|e| match *e {
            WireEvent::KdeRelease { blur_id, surface_id: s } if s == surface_id => Some(blur_id),
            _ => None,
        }).collect()
    }
}

fn spawn_strict_compositor(
    mut server: UnixStream,
    blur: MockBlur,
) -> (Arc<Mutex<WireState>>, std::thread::JoinHandle<()>) {
    let state = Arc::new(Mutex::new(WireState::default()));
    let out = state.clone();
    let handle = std::thread::spawn(move || {
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut shells = HashSet::<u32>::new();
        let mut layers = HashMap::<u32, u32>::new();
        let mut ext_managers = HashSet::<u32>::new();
        let mut kde_managers = HashSet::<u32>::new();

        let mut live_surfaces = HashSet::<u32>::new();
        let mut dead_surfaces = HashSet::<u32>::new();
        let mut live_regions = HashMap::<u32, Vec<RegionRect>>::new();
        let mut dead_regions = HashSet::<u32>::new();
        let mut ext_effects = HashMap::<u32, u32>::new();
        let mut surface_ext_effect = HashMap::<u32, u32>::new();
        let mut dead_ext_effects = HashSet::<u32>::new();
        let mut kde_blurs = HashMap::<u32, u32>::new();
        let mut surface_kde_blur = HashMap::<u32, u32>::new();
        let mut dead_kde_blurs = HashSet::<u32>::new();

        let mut serial = 1u32;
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

            if dead_surfaces.contains(&sender_id)
                || dead_regions.contains(&sender_id)
                || dead_ext_effects.contains(&sender_id)
                || dead_kde_blurs.contains(&sender_id)
            {
                out.lock().unwrap().violations.push(format!(
                    "request opcode {opcode} sent to destroyed object id {sender_id}"
                ));
                continue;
            }

            if sender_id == 1 && opcode == 1 && payload.len() >= 4 {
                let reg_id = u32_at(&payload, 0);
                registries.insert(reg_id);
                let mut globals: Vec<(u32, &str, u32)> = vec![
                    (1, "wl_compositor", 6),
                    (2, "zwlr_layer_shell_v1", 4),
                    (3, "wl_output", 4),
                ];
                match blur {
                    MockBlur::Ext { .. } => globals.push((10, "ext_background_effect_manager_v1", 1)),
                    MockBlur::Kde => globals.push((10, "org_kde_kwin_blur_manager", 1)),
                }
                for (name, iface, ver) in globals {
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
                let Some((iface, after_str)) = str_at(&payload, 4) else { continue };
                let new_id_off = after_str + 4;
                if payload.len() < new_id_off + 4 { continue; }
                let new_id = u32_at(&payload, new_id_off);
                match iface.as_str() {
                    "wl_compositor" => { compositors.insert(new_id); }
                    "zwlr_layer_shell_v1" => { shells.insert(new_id); }
                    "ext_background_effect_manager_v1" => {
                        ext_managers.insert(new_id);
                        out.lock().unwrap().ext_manager_binds += 1;
                        if let MockBlur::Ext { initial_caps } = blur {
                            send_msg(&mut server, new_id, 0, &initial_caps.to_ne_bytes()).ok();
                        }
                    }
                    "org_kde_kwin_blur_manager" => {
                        kde_managers.insert(new_id);
                        out.lock().unwrap().kde_manager_binds += 1;
                    }
                    _ => {}
                }
            } else if compositors.contains(&sender_id) && opcode == 0 && payload.len() >= 4 {
                let surface_id = u32_at(&payload, 0);
                if !live_surfaces.insert(surface_id) {
                    out.lock().unwrap().violations.push(format!("duplicate live wl_surface {surface_id}"));
                }
            } else if compositors.contains(&sender_id) && opcode == 1 && payload.len() >= 4 {
                let region_id = u32_at(&payload, 0);
                if live_regions.insert(region_id, Vec::new()).is_some() {
                    out.lock().unwrap().violations.push(format!("duplicate live wl_region {region_id}"));
                }
            } else if live_regions.contains_key(&sender_id) {
                match opcode {
                    0 => {
                        live_regions.remove(&sender_id);
                        dead_regions.insert(sender_id);
                    }
                    1 if payload.len() >= 16 => {
                        let rect = RegionRect {
                            x: u32_at(&payload, 0) as i32,
                            y: u32_at(&payload, 4) as i32,
                            width: u32_at(&payload, 8) as i32,
                            height: u32_at(&payload, 12) as i32,
                        };
                        if rect.width <= 0 || rect.height <= 0 {
                            out.lock().unwrap().violations.push(format!("non-positive wl_region.add {rect:?}"));
                        }
                        if let Some(rects) = live_regions.get_mut(&sender_id) {
                            rects.push(rect);
                        }
                    }
                    _ => {}
                }
            } else if shells.contains(&sender_id) && opcode == 0 && payload.len() >= 8 {
                let layer_id = u32_at(&payload, 0);
                layers.insert(layer_id, u32_at(&payload, 4));
                let mut cfg = Vec::new();
                push_u32(&mut cfg, serial);
                serial += 1;
                push_u32(&mut cfg, SURFACE_SIZE.0);
                push_u32(&mut cfg, SURFACE_SIZE.1);
                send_msg(&mut server, layer_id, 0, &cfg).ok();
            } else if shells.contains(&sender_id) && opcode == 1 {
                shells.remove(&sender_id);
            } else if layers.contains_key(&sender_id) && opcode == 7 {
                layers.remove(&sender_id);
            } else if ext_managers.contains(&sender_id) {
                match opcode {
                    0 => {
                        ext_managers.remove(&sender_id);
                        out.lock().unwrap().ext_manager_destroys += 1;
                    }
                    1 if payload.len() >= 8 => {
                        let effect_id = u32_at(&payload, 0);
                        let surface_id = u32_at(&payload, 4);
                        let mut st = out.lock().unwrap();
                        if !live_surfaces.contains(&surface_id) {
                            st.violations.push(format!("get_background_effect on dead wl_surface {surface_id}"));
                        }
                        if surface_ext_effect.contains_key(&surface_id) {
                            st.violations.push(format!("background_effect_exists on wl_surface {surface_id}"));
                        }
                        if ext_effects.contains_key(&effect_id) {
                            st.violations.push(format!("duplicate ext_background_effect_surface_v1 {effect_id}"));
                        }
                        ext_effects.insert(effect_id, surface_id);
                        surface_ext_effect.insert(surface_id, effect_id);
                        st.events.push(WireEvent::ExtGetBackgroundEffect { effect_id, surface_id });
                    }
                    _ => {}
                }
            } else if ext_effects.contains_key(&sender_id) {
                match opcode {
                    0 => {
                        let surface_id = ext_effects.remove(&sender_id).unwrap();
                        surface_ext_effect.remove(&surface_id);
                        dead_ext_effects.insert(sender_id);
                        out.lock().unwrap().events.push(WireEvent::ExtDestroyEffect {
                            effect_id: sender_id,
                            surface_id,
                        });
                    }
                    1 if payload.len() >= 4 => {
                        let surface_id = ext_effects[&sender_id];
                        let region_id = u32_at(&payload, 0);
                        let mut st = out.lock().unwrap();
                        if !live_surfaces.contains(&surface_id) {
                            st.violations.push(format!("surface_destroyed: set_blur_region on {surface_id}"));
                        }
                        let region = if region_id == 0 {
                            None
                        } else if let Some(rects) = live_regions.get(&region_id) {
                            Some((region_id, rects.clone()))
                        } else {
                            st.violations.push(format!("set_blur_region with dead wl_region {region_id}"));
                            Some((region_id, Vec::new()))
                        };
                        st.events.push(WireEvent::ExtSetBlurRegion {
                            effect_id: sender_id,
                            surface_id,
                            region,
                        });
                    }
                    _ => {}
                }
            } else if kde_managers.contains(&sender_id) {
                match opcode {
                    0 if payload.len() >= 8 => {
                        let blur_id = u32_at(&payload, 0);
                        let surface_id = u32_at(&payload, 4);
                        let mut st = out.lock().unwrap();
                        if !live_surfaces.contains(&surface_id) {
                            st.violations.push(format!("kde_blur.create on dead wl_surface {surface_id}"));
                        }
                        if surface_kde_blur.contains_key(&surface_id) {
                            st.violations.push(format!("kde_blur.create while surface {surface_id} has live blur"));
                        }
                        kde_blurs.insert(blur_id, surface_id);
                        surface_kde_blur.insert(surface_id, blur_id);
                        st.events.push(WireEvent::KdeCreate { blur_id, surface_id });
                    }
                    1 if payload.len() >= 4 => {
                        let surface_id = u32_at(&payload, 0);
                        let mut st = out.lock().unwrap();
                        if !live_surfaces.contains(&surface_id) {
                            st.violations.push(format!("kde_blur.unset on dead wl_surface {surface_id}"));
                        }
                        st.events.push(WireEvent::KdeUnset { surface_id });
                    }
                    _ => {}
                }
            } else if kde_blurs.contains_key(&sender_id) {
                match opcode {
                    0 => {
                        let surface_id = kde_blurs[&sender_id];
                        let mut st = out.lock().unwrap();
                        if !live_surfaces.contains(&surface_id) {
                            st.violations.push(format!("kde_blur.commit on dead wl_surface {surface_id}"));
                        }
                        st.events.push(WireEvent::KdeCommit { blur_id: sender_id, surface_id });
                    }
                    1 if payload.len() >= 4 => {
                        let surface_id = kde_blurs[&sender_id];
                        let region_id = u32_at(&payload, 0);
                        let mut st = out.lock().unwrap();
                        if !live_surfaces.contains(&surface_id) {
                            st.violations.push(format!("kde_blur.set_region on dead wl_surface {surface_id}"));
                        }
                        let region = if region_id == 0 {
                            None
                        } else if let Some(rects) = live_regions.get(&region_id) {
                            Some((region_id, rects.clone()))
                        } else {
                            st.violations.push(format!("kde_blur.set_region with dead wl_region {region_id}"));
                            Some((region_id, Vec::new()))
                        };
                        st.events.push(WireEvent::KdeSetRegion {
                            blur_id: sender_id,
                            surface_id,
                            region,
                        });
                    }
                    2 => {
                        let surface_id = kde_blurs.remove(&sender_id).unwrap();
                        surface_kde_blur.remove(&surface_id);
                        dead_kde_blurs.insert(sender_id);
                        out.lock().unwrap().events.push(WireEvent::KdeRelease {
                            blur_id: sender_id,
                            surface_id,
                        });
                    }
                    _ => {}
                }
            } else if live_surfaces.contains(&sender_id) && opcode == 0 {
                let mut st = out.lock().unwrap();
                if let Some(&effect_id) = surface_ext_effect.get(&sender_id) {
                    st.violations.push(format!(
                        "wl_surface {sender_id} destroyed while ext_background_effect_surface_v1 {effect_id} live"
                    ));
                }
                if let Some(&blur_id) = surface_kde_blur.get(&sender_id) {
                    st.violations.push(format!(
                        "wl_surface {sender_id} destroyed while org_kde_kwin_blur {blur_id} live"
                    ));
                }
                live_surfaces.remove(&sender_id);
                dead_surfaces.insert(sender_id);
                st.events.push(WireEvent::DestroySurface { surface_id: sender_id });
            }
        }

        let mut st = out.lock().unwrap();
        if !live_regions.is_empty() {
            st.violations.push(format!("leaked live wl_region(s): {:?}", live_regions.keys().collect::<Vec<_>>()));
        }
        if !ext_effects.is_empty() {
            st.violations.push(format!("leaked live ext_background_effect_surface_v1(s): {ext_effects:?}"));
        }
        if !kde_blurs.is_empty() {
            st.violations.push(format!("leaked live org_kde_kwin_blur(s): {kde_blurs:?}"));
        }
    });
    (state, handle)
}

#[derive(Clone, Copy)]
struct CardState {
    mounted: bool,
    opacity: f32,
    x: f32,
}

fn new_card_runtime() -> Runtime<CardState> {
    let view = |s: &CardState, _: &mut Cx<CardState>| {
        let mut root = el().w_full().h_full();
        if s.mounted {
            root = root.child(
                el().key("card")
                    .absolute(s.x, CARD_Y)
                    .size(CARD_W, CARD_H)
                    .radius(CARD_RADIUS)
                    .opacity(s.opacity)
                    .fill(Color::BLACK.alpha(0.5))
                    .system_material(SystemMaterial::Popover),
            );
        }
        root
    };
    Runtime::new(
        CardState { mounted: true, opacity: 1.0, x: CARD_X },
        view,
        (SURFACE_SIZE.0 as f32, SURFACE_SIZE.1 as f32),
        Env::new(true, 1.0),
    )
}

fn display_handle(host: &Connection) -> RawDisplayHandle {
    RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ))
}

fn expected_card_rects(rt: &Runtime<CardState>) -> Vec<RegionRect> {
    let region = build_elements_region(
        rt.core().paint.wayland_material_blurs(),
        rt.core().paint.has_materials(),
        1.0,
        (SURFACE_SIZE.0 as i32, SURFACE_SIZE.1 as i32),
    );
    build_blur_region_rects(&region)
}

fn assert_card_rect_bounds(rects: &[RegionRect], expected_x: i32) {
    assert!(!rects.is_empty(), "card blur wl_region must contain rects");
    let min_x = rects.iter().map(|r| r.x).min().unwrap();
    let min_y = rects.iter().map(|r| r.y).min().unwrap();
    let max_x = rects.iter().map(|r| r.x + r.width).max().unwrap();
    let max_y = rects.iter().map(|r| r.y + r.height).max().unwrap();
    assert_eq!(
        (min_x, min_y, max_x, max_y),
        (expected_x, CARD_Y as i32, expected_x + CARD_W as i32, (CARD_Y + CARD_H) as i32),
    );
}

struct OverlaySession {
    // Declared before `layer` so `SurfaceBlur` drops strictly before `LayerSurface`'s `wl_surface`.
    blur: SurfaceBlur,
    layer: LayerSurface,
    surface_id: u32,
}

impl OverlaySession {
    fn show(host: &Connection, display: RawDisplayHandle, rt: &mut Runtime<CardState>) -> Self {
        let placement = Placement {
            size: (SURFACE_SIZE.0 as f32, SURFACE_SIZE.1 as f32),
            edge: ScreenEdge::Top,
            margin: 0.0,
            align: Align::Start,
            inset: 0.0,
        };
        let mut layer = LayerSurface::new(
            display,
            "blur-material-overlay",
            placement,
            false,
            &OverlayOptions::default(),
            Some(3),
            false,
        )
        .expect("layer surface");
        while !layer.is_configured() && layer.is_live() {
            host_read_once(host);
            let _ = layer.dispatch();
        }
        assert!(layer.is_configured());
        let (raw_display, raw_window) = layer.raw_handles();
        let mut blur = SurfaceBlur::from_raw_handles(raw_display, raw_window).expect("surface blur");
        let surface_id = blur.surface_id().expect("live wl_surface id");

        // Configure-time backdrop sync (matching `OverlayCore::sync_window_backdrop`).
        let outcome = blur.sync_backdrop(
            WindowBackdrop::None,
            true,
            Some(rune_gpu::CompositeAlphaMode::PreMultiplied),
            false,
            RegionSpec::from_surface(SURFACE_SIZE, 1.0, 0.0),
            rt.core().paint.wayland_material_blurs(),
            rt.core().paint.has_materials(),
            1.0,
            true,
            false,
        );
        assert_eq!(outcome.active, WindowBackdrop::None);
        assert!(outcome.material_blur_enabled);
        rt.core_mut().set_window_backdrop(outcome.active);
        rt.core_mut().set_window_backdrop_supported_mask(outcome.supported_mask);
        rt.core_mut().set_wayland_blur_materials(outcome.material_blur_enabled);
        host.roundtrip().unwrap();
        Self { blur, layer, surface_id }
    }

    fn present_frame(&mut self, host: &Connection, rt: &mut Runtime<CardState>, t: f64) {
        rt.frame(t);
        self.blur.sync_frame_materials(
            WindowBackdrop::None,
            true,
            Some(rune_gpu::CompositeAlphaMode::PreMultiplied),
            false,
            SURFACE_SIZE,
            1.0,
            rt.core().paint.wayland_material_blurs(),
            rt.core().paint.has_materials(),
            true,
        );
        host.roundtrip().unwrap();
    }

    fn hide(self, host: &Connection, rt: &mut Runtime<CardState>) {
        drop(self.blur);
        drop(self.layer);
        rt.core_mut().clear_wayland_backdrop();
        host.roundtrip().unwrap();
    }
}

/// Shared setup for cases 1–3: show one card with `El::system_material(SystemMaterial::Popover)`,
/// fade it to `opacity(0.0)`, then hide/release the surface and clear Wayland backdrop state.
fn run_surface1_fade_and_hide_ext(
    host: &Connection,
    display: RawDisplayHandle,
    rt: &mut Runtime<CardState>,
    wire: &Arc<Mutex<WireState>>,
) -> (u32, SharedGlobalsHandle) {
    let mut s1 = OverlaySession::show(host, display, rt);
    let s1_id = s1.surface_id;
    let holder = s1.layer.globals_handle();
    assert!(wire.lock().unwrap().ext_effects_for(s1_id).is_empty());

    // Frame 1: card visible at full opacity -> 1 get_background_effect + 1 card wl_region.
    s1.present_frame(host, rt, 0.0);
    let expected = expected_card_rects(rt);
    assert_card_rect_bounds(&expected, CARD_X as i32);
    let (effect_id, first_region_id) = {
        let st = wire.lock().unwrap();
        let effects = st.ext_effects_for(s1_id);
        assert_eq!(effects.len(), 1);
        let sets = st.ext_region_sets_for(s1_id);
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].0, effects[0]);
        let (reg_id, rects) = sets[0].1.as_ref().expect("non-null blur region");
        assert_eq!(rects, &expected);
        (effects[0], *reg_id)
    };

    // Frame 2: card faded to opacity(0.0) -> explicit empty wl_region on the same effect.
    rt.update(|s, tx| { s.opacity = 0.0; tx.instant(); });
    s1.present_frame(host, rt, 0.016);
    assert!(rt.core().paint.has_materials() && rt.core().paint.wayland_material_blurs().is_empty());
    {
        let st = wire.lock().unwrap();
        assert_eq!(st.ext_effects_for(s1_id), vec![effect_id]);
        let sets = st.ext_region_sets_for(s1_id);
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[1].0, effect_id);
        let (reg_id, rects) = sets[1].1.as_ref().expect("explicit empty wl_region");
        assert_ne!(*reg_id, first_region_id);
        assert!(rects.is_empty(), "opacity(0.0) card must clear blur with an empty wl_region");
    }

    // Hide: destroy effect strictly before wl_surface.destroy, and clear PaintState materials.
    s1.hide(host, rt);
    assert!(!rt.core().paint.has_materials() && rt.core().paint.wayland_material_blurs().is_empty());
    {
        let st = wire.lock().unwrap();
        assert_eq!(st.ext_destroys_for(s1_id), vec![effect_id]);
        let destroy_effect_idx = st.events.iter().position(|e| {
            matches!(e, WireEvent::ExtDestroyEffect { effect_id: eid, surface_id } if *eid == effect_id && *surface_id == s1_id)
        }).expect("ext_background_effect_surface_v1.destroy recorded");
        let destroy_surface_idx = st.events.iter().position(|e| {
            matches!(e, WireEvent::DestroySurface { surface_id } if *surface_id == s1_id)
        }).expect("wl_surface.destroy recorded");
        assert!(destroy_effect_idx < destroy_surface_idx, "effect must destroy before wl_surface");
    }

    (s1_id, holder)
}

#[test]
fn ext_blur_dropped_material_after_release_sends_no_effect_on_next_surface() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (wire, server_thread) = spawn_strict_compositor(server, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_handle(&host);
    let mut rt = new_card_runtime();

    let (s1_id, holder) = run_surface1_fade_and_hide_ext(&host, display, &mut rt, &wire);

    // Case 1: view drops the material, then show -> new wl_surface gets no get_background_effect
    // before or after its first frame.
    rt.update(|s, tx| { s.mounted = false; tx.instant(); });
    let mut s2 = OverlaySession::show(&host, display, &mut rt);
    let s2_id = s2.surface_id;
    assert_ne!(s1_id, s2_id);
    {
        let st = wire.lock().unwrap();
        assert!(st.ext_effects_for(s2_id).is_empty(), "no get_background_effect at configure");
        assert!(st.ext_region_sets_for(s2_id).is_empty());
    }

    s2.present_frame(&host, &mut rt, 0.032);
    assert!(!rt.core().paint.has_materials());
    {
        let st = wire.lock().unwrap();
        assert!(st.ext_effects_for(s2_id).is_empty(), "no get_background_effect after Frame 1");
        assert!(st.ext_region_sets_for(s2_id).is_empty());
    }

    s2.hide(&host, &mut rt);
    drop(holder);
    drop(host);
    server_thread.join().unwrap();

    let st = wire.lock().unwrap();
    assert!(st.violations.is_empty(), "protocol violations: {:?}", st.violations);
    assert!(st.ext_destroys_for(s2_id).is_empty());
    assert_eq!((st.ext_manager_binds, st.ext_manager_destroys), (1, 1));
    Ok(())
}

#[test]
fn ext_blur_restored_card_after_release_sends_one_effect_and_region_on_first_frame_only()
-> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (wire, server_thread) = spawn_strict_compositor(server, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_handle(&host);
    let mut rt = new_card_runtime();

    let (s1_id, holder) = run_surface1_fade_and_hide_ext(&host, display, &mut rt, &wire);

    // Case 2: card fades back to full opacity, then show -> zero blur requests at configure, then
    // exactly one get_background_effect and one wl_region holding the card's rect on Frame 1.
    rt.update(|s, tx| { s.opacity = 1.0; tx.instant(); });
    let mut s2 = OverlaySession::show(&host, display, &mut rt);
    let s2_id = s2.surface_id;
    assert_ne!(s1_id, s2_id);
    {
        let st = wire.lock().unwrap();
        assert!(st.ext_effects_for(s2_id).is_empty(), "no get_background_effect before Frame 1");
        assert!(st.ext_region_sets_for(s2_id).is_empty(), "no set_blur_region before Frame 1");
    }

    s2.present_frame(&host, &mut rt, 0.032);
    let expected = expected_card_rects(&rt);
    assert_card_rect_bounds(&expected, CARD_X as i32);
    let effect_id = {
        let st = wire.lock().unwrap();
        let effects = st.ext_effects_for(s2_id);
        assert_eq!(effects.len(), 1, "Frame 1 must send exactly one get_background_effect");
        let sets = st.ext_region_sets_for(s2_id);
        assert_eq!(sets.len(), 1, "Frame 1 must send exactly one wl_region");
        assert_eq!(sets[0].0, effects[0]);
        let (reg_id, rects) = sets[0].1.as_ref().expect("non-null card wl_region");
        assert_ne!(*reg_id, 0);
        assert_eq!(rects, &expected);
        effects[0]
    };

    // Presenting an unchanged second frame sends no duplicate effect or region.
    s2.present_frame(&host, &mut rt, 0.048);
    {
        let st = wire.lock().unwrap();
        assert_eq!(st.ext_effects_for(s2_id), vec![effect_id]);
        assert_eq!(st.ext_region_sets_for(s2_id).len(), 1);
    }

    s2.hide(&host, &mut rt);
    drop(holder);
    drop(host);
    server_thread.join().unwrap();

    let st = wire.lock().unwrap();
    assert!(st.violations.is_empty(), "protocol violations: {:?}", st.violations);
    assert_eq!(st.ext_destroys_for(s2_id), vec![effect_id]);
    assert_eq!((st.ext_manager_binds, st.ext_manager_destroys), (1, 1));
    Ok(())
}

#[test]
fn ext_blur_hidden_build_then_drop_material_sends_no_effect_at_configure_or_frame()
-> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (wire, server_thread) = spawn_strict_compositor(server, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_handle(&host);
    let mut rt = new_card_runtime();

    let (s1_id, holder) = run_surface1_fade_and_hide_ext(&host, display, &mut rt, &wire);

    // Case 3: while hidden, a build records the material (hidden commit), then an update takes
    // the card away before show. PaintState still carries `has_materials == true` at configure,
    // yet SurfaceBlur must send no get_background_effect at configure or on Frame 1.
    rt.update(|s, tx| { s.opacity = 1.0; s.x = 16.0; tx.instant(); });
    rt.frame(0.032);
    assert!(rt.core().paint.has_materials() && rt.core().paint.wayland_material_blurs().is_empty());
    rt.update(|s, tx| { s.mounted = false; tx.instant(); });
    assert!(rt.core().paint.has_materials(), "stale has_materials persists until Frame 1");

    let mut s2 = OverlaySession::show(&host, display, &mut rt);
    let s2_id = s2.surface_id;
    assert_ne!(s1_id, s2_id);
    {
        let st = wire.lock().unwrap();
        assert!(st.ext_effects_for(s2_id).is_empty(), "no get_background_effect at configure");
        assert!(st.ext_region_sets_for(s2_id).is_empty());
    }

    s2.present_frame(&host, &mut rt, 0.048);
    assert!(!rt.core().paint.has_materials());
    {
        let st = wire.lock().unwrap();
        assert!(st.ext_effects_for(s2_id).is_empty(), "no get_background_effect on Frame 1");
        assert!(st.ext_region_sets_for(s2_id).is_empty());
    }

    s2.hide(&host, &mut rt);
    drop(holder);
    drop(host);
    server_thread.join().unwrap();

    let st = wire.lock().unwrap();
    assert!(st.violations.is_empty(), "protocol violations: {:?}", st.violations);
    assert!(st.ext_destroys_for(s2_id).is_empty());
    assert_eq!((st.ext_manager_binds, st.ext_manager_destroys), (1, 1));
    Ok(())
}

#[cfg(feature = "kde-blur")]
#[test]
fn kde_blur_material_release_and_next_surface_reuse_on_wire() -> std::io::Result<()> {
    let (client, server) = UnixStream::pair()?;
    let (wire, server_thread) = spawn_strict_compositor(server, MockBlur::Kde);
    let Ok(host) = Connection::from_socket(client) else { return Ok(()) };
    let display = display_handle(&host);
    let mut rt = new_card_runtime();

    // Surface 1: show card -> Frame 1 creates + commits card region -> fade to opacity(0.0)
    // unsets + releases -> hide leaves no duplicate unset/release.
    let mut s1 = OverlaySession::show(&host, display, &mut rt);
    let s1_id = s1.surface_id;
    let holder = s1.layer.globals_handle();
    assert!(wire.lock().unwrap().kde_creates_for(s1_id).is_empty());

    s1.present_frame(&host, &mut rt, 0.0);
    let expected1 = expected_card_rects(&rt);
    assert_card_rect_bounds(&expected1, CARD_X as i32);
    let blur1_id = {
        let st = wire.lock().unwrap();
        let creates = st.kde_creates_for(s1_id);
        assert_eq!(creates.len(), 1);
        assert_eq!(st.kde_commits_for(s1_id), vec![creates[0]]);
        let sets = st.kde_region_sets_for(s1_id);
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].0, creates[0]);
        let (reg_id, rects) = sets[0].1.as_ref().expect("KDE card wl_region");
        assert_ne!(*reg_id, 0);
        assert_eq!(rects, &expected1);
        creates[0]
    };

    rt.update(|s, tx| { s.opacity = 0.0; tx.instant(); });
    s1.present_frame(&host, &mut rt, 0.016);
    {
        let st = wire.lock().unwrap();
        assert_eq!(st.kde_unsets_for(s1_id), 1);
        assert_eq!(st.kde_releases_for(s1_id), vec![blur1_id]);
    }
    s1.hide(&host, &mut rt);
    {
        let st = wire.lock().unwrap();
        assert_eq!(st.kde_unsets_for(s1_id), 1, "hide after fade must not double-unset");
        assert_eq!(st.kde_releases_for(s1_id), vec![blur1_id]);
    }

    // Surface 2: hidden build records material, then card is removed -> zero KDE blur traffic.
    rt.update(|s, tx| { s.opacity = 1.0; tx.instant(); });
    rt.frame(0.032);
    assert!(rt.core().paint.has_materials());
    rt.update(|s, tx| { s.mounted = false; tx.instant(); });
    let mut s2 = OverlaySession::show(&host, display, &mut rt);
    let s2_id = s2.surface_id;
    assert!(wire.lock().unwrap().kde_creates_for(s2_id).is_empty());
    s2.present_frame(&host, &mut rt, 0.048);
    assert!(wire.lock().unwrap().kde_creates_for(s2_id).is_empty());
    s2.hide(&host, &mut rt);

    // Surface 3: card returns at opacity(1.0) -> zero requests at configure, one create + region
    // + commit on Frame 1, and unset + release strictly before wl_surface.destroy on hide.
    rt.update(|s, tx| { s.mounted = true; s.opacity = 1.0; s.x = 40.0; tx.instant(); });
    let mut s3 = OverlaySession::show(&host, display, &mut rt);
    let s3_id = s3.surface_id;
    assert!(wire.lock().unwrap().kde_creates_for(s3_id).is_empty());

    s3.present_frame(&host, &mut rt, 0.064);
    let expected3 = expected_card_rects(&rt);
    assert_card_rect_bounds(&expected3, 40);
    let blur3_id = {
        let st = wire.lock().unwrap();
        let creates = st.kde_creates_for(s3_id);
        assert_eq!(creates.len(), 1);
        assert_eq!(st.kde_commits_for(s3_id), vec![creates[0]]);
        let sets = st.kde_region_sets_for(s3_id);
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].0, creates[0]);
        let (reg_id, rects) = sets[0].1.as_ref().expect("KDE restored card wl_region");
        assert_ne!(*reg_id, 0);
        assert_eq!(rects, &expected3);
        creates[0]
    };

    s3.hide(&host, &mut rt);
    drop(holder);
    drop(host);
    server_thread.join().unwrap();

    let st = wire.lock().unwrap();
    assert!(st.violations.is_empty(), "protocol violations: {:?}", st.violations);
    assert_eq!(st.kde_unsets_for(s3_id), 1);
    assert_eq!(st.kde_releases_for(s3_id), vec![blur3_id]);
    assert_eq!(st.kde_manager_binds, 1);
    Ok(())
}
