use super::*;
use crate::native_surface::{NativeSurface, SurfaceFit, synthetic};
use crate::{Align, Color, Cx, El, Env, ManualClock, Runtime, Tx, col, el};
use std::time::Duration;

fn config() -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        width: 400,
        height: 200,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

struct SurfaceState {
    primary: NativeSurface,
    secondary: NativeSurface,
    use_secondary: bool,
    show_both: bool,
    swap_order: bool,
    fit: SurfaceFit,
    filter: crate::ImageFilter,
    anchor: [Align; 2],
    unscaled: bool,
    size: (f32, f32),
    offset_x: f32,
    radius: f32,
    clip_width: f32,
    fade_top: f32,
    opacity: f32,
    rect_before: bool,
    polls: u32,
    poll_changes: bool,
}

impl SurfaceState {
    fn new() -> Self {
        let primary = NativeSurface::new();
        primary.push_bytes(synthetic(16, 16, 1), 1).unwrap();
        let secondary = NativeSurface::new();
        secondary.push_bytes(synthetic(16, 16, 2), 2).unwrap();
        Self {
            primary,
            secondary,
            use_secondary: false,
            show_both: false,
            swap_order: false,
            fit: SurfaceFit::Fit,
            filter: crate::ImageFilter::Linear,
            anchor: [Align::Center, Align::Center],
            unscaled: false,
            size: (120.0, 80.0),
            offset_x: 0.0,
            radius: 0.0,
            clip_width: 200.0,
            fade_top: 0.0,
            opacity: 1.0,
            rect_before: false,
            polls: 0,
            poll_changes: false,
        }
    }
}

fn surface_view(s: &SurfaceState, _: &mut Cx<SurfaceState>) -> El {
    let active = if s.use_secondary { &s.secondary } else { &s.primary };
    let make_surface = |surf: &NativeSurface, key: &'static str| {
        el().key(key)
            .size(s.size.0, s.size.1)
            .radius(s.radius)
            .opacity(s.opacity)
            .native_surface(surf, s.fit)
            .image_filter(s.filter)
            .surface_anchor(s.anchor[0], s.anchor[1])
            .surface_unscaled(s.unscaled)
    };
    let mut inner = col().key("inner").w(s.clip_width).h(100.0).clip_rounded(0.0);
    if s.fade_top > 0.0 {
        inner = inner.clip_fade(0.0, s.fade_top, 0.0, 0.0);
    }
    let badge = el().key("badge").size(10.0, 10.0).fill(Color::WHITE);
    if s.rect_before {
        inner = inner.child(badge);
    }
    if s.show_both {
        let (first, second) = if s.swap_order { (&s.secondary, &s.primary) } else { (&s.primary, &s.secondary) };
        inner = inner
            .child(make_surface(first, "s1"))
            .child(make_surface(second, "s2"));
    } else {
        inner = inner.child(el().key("pad").pl(s.offset_x).child(make_surface(active, "s1")));
    }
    if !s.rect_before {
        inner = inner.child(el().key("badge-after").size(10.0, 10.0).fill(Color::WHITE));
    }
    el().key("root").size(200.0, 100.0).child(inner)
}

const PERIOD: Duration = Duration::from_secs(5);

fn surface_poll(s: &mut SurfaceState, _: f64, tx: &mut Tx) -> bool {
    s.polls += 1;
    tx.wake_after(PERIOD);
    s.poll_changes
}

/// Present-counting resting window harness with a `NativeSurface`, matching `Host`'s timer-wake
/// and quiet-timer paths.
struct SurfaceHost {
    rt: Runtime<SurfaceState>,
    presented: Option<Presented>,
    config: wgpu::SurfaceConfiguration,
    idle: bool,
    presents: u32,
}

impl SurfaceHost {
    fn new() -> Self {
        let mut rt = Runtime::new(SurfaceState::new(), surface_view, (200.0, 100.0), Env::new(false, 2.0));
        rt.frame.set_test_clock(ManualClock::new(1.0 / crate::frame::clock::RESUME_STEP));
        rt.poll = Some(surface_poll);
        let mut host = Self { rt, presented: None, config: config(), idle: false, presents: 0 };
        host.frame(false);
        host
    }

    fn frame(&mut self, quiet: bool) -> bool {
        self.rt.frame.test_clock_mut().unwrap().step();
        let animating = self.rt.frame(crate::frame::clock::RESUME_STEP);
        if quiet && self.presented.as_ref().is_some_and(|p| p.unchanged(&self.rt, &self.config, animating, None)) {
            return false;
        }
        self.idle = Presented::settle(&mut self.presented, &self.rt, &self.config, animating, None, true, false);
        self.presents += 1;
        true
    }

    fn timer_wake(&mut self) -> bool {
        let due = self.rt.wake_deadline().expect("a timer is armed");
        let clock = self.rt.frame.test_clock_mut().unwrap();
        clock.seek(clock.now().max(due));
        let rests = self.idle && Presented::is_valid(&self.presented);
        let frame = match rests.then(|| self.rt.resting_wake()).flatten() {
            Some(stale) => {
                let frame = stale || self.rt.stale();
                self.rt.resting_wake_frame(frame);
                frame
            }
            None => true,
        };
        frame && self.frame(true)
    }
}

#[test]
fn quiet_timer_on_resting_window_with_unchanged_native_surface_skips_present_and_presents_on_change() {
    let mut host = SurfaceHost::new();
    assert!(host.idle && Presented::is_valid(&host.presented), "resting frame records Presented");
    assert_eq!(host.rt.surfaces.len(), 1);
    assert_eq!(host.presents, 1);

    // Waiting work still keeps due timers on the quiet-timer path (so pull_video runs).
    assert!(!host.rt.rests(), "a native surface keeps due timers on the quiet-timer path");

    // Repeated quiet timer wakes with no visual change present nothing (whether poll returns false
    // or returns true without changing pixels).
    for poll_changes in [false, true] {
        host.rt.state.poll_changes = poll_changes;
        let presents = host.presents;
        let polls = host.rt.state.polls;
        for _ in 0..4 {
            assert!(!host.timer_wake(), "unchanged NativeSurface must not present (poll_changes={poll_changes})");
        }
        assert_eq!(host.presents, presents, "present count stays unchanged while surface is still");
        assert_eq!(host.rt.state.polls, polls + 4, "each timer still polled");
        let p = host.presented.as_ref().unwrap();
        assert!(p.same(&host.rt, &host.config));
        assert!(p.unchanged(&host.rt, &host.config, false, None));
    }

    // Pushing a new picture presents once, then rests again.
    host.rt.state.poll_changes = false;
    host.rt.state.primary.push_bytes(synthetic(16, 16, 9), 2).unwrap();
    assert!(!host.presented.as_ref().unwrap().same(&host.rt, &host.config));
    assert!(host.timer_wake(), "a newly pushed frame must present");
    assert_eq!(host.presents, 2);
    assert!(!host.timer_wake(), "after presenting the new frame, subsequent unchanged wakes rest");
    assert_eq!(host.presents, 2);

    // Mirroring flips the stamp and presents once; repeating the same mirror value rests.
    host.rt.state.primary.set_mirrored(true);
    assert!(host.timer_wake(), "set_mirrored(true) must present");
    assert_eq!(host.presents, 3);
    host.rt.state.primary.set_mirrored(true);
    assert!(!host.timer_wake(), "redundant set_mirrored(true) must not present");
    assert_eq!(host.presents, 3);

    // Clearing a populated surface presents once; clearing again while empty rests.
    host.rt.state.primary.clear();
    assert!(host.timer_wake(), "clearing a populated surface must present");
    assert_eq!(host.presents, 4);
    host.rt.state.primary.clear();
    assert!(!host.timer_wake(), "clearing an already-empty surface must not present");
    assert_eq!(host.presents, 4);

    // Re-pushing a frame presents again (no ABA collision with prior cleared frame).
    host.rt.state.primary.push_bytes(synthetic(16, 16, 1), 1).unwrap();
    assert!(host.timer_wake(), "re-pushing after clear must present");
    assert_eq!(host.presents, 5);
    assert!(!host.timer_wake());
    assert_eq!(host.presents, 5);
}

#[test]
fn presented_same_detects_every_native_surface_draw_property_change() {
    let mut host = SurfaceHost::new();
    let assert_changed_and_rests = |host: &mut SurfaceHost, label: &str, mutate: fn(&mut SurfaceState)| {
        let before = host.presents;
        host.rt.update(|s, tx| {
            mutate(s);
            tx.instant();
        });
        assert!(host.timer_wake(), "{label} must present");
        assert_eq!(host.presents, before + 1, "{label} presents exactly once");
        assert!(host.idle && Presented::is_valid(&host.presented), "{label} settles after instant change");
        assert!(!host.timer_wake(), "{label} rests on the next unchanged timer wake");
        assert_eq!(host.presents, before + 1);
    };

    // Different NativeSurface handle.
    assert_changed_and_rests(&mut host, "different surface", |s| s.use_secondary = true);
    // Geometry (rect position and size).
    assert_changed_and_rests(&mut host, "rect position", |s| s.offset_x = 12.0);
    assert_changed_and_rests(&mut host, "rect size", |s| s.size = (100.0, 60.0));
    // Radii.
    assert_changed_and_rests(&mut host, "radii", |s| s.radius = 8.0);
    // Fit.
    assert_changed_and_rests(&mut host, "fit", |s| s.fit = SurfaceFit::Fill);
    // Sampling filter.
    assert_changed_and_rests(&mut host, "image_filter", |s| s.filter = crate::ImageFilter::Nearest);
    // Place (anchor and unscaled).
    assert_changed_and_rests(&mut host, "place anchor", |s| s.anchor = [Align::Start, Align::End]);
    assert_changed_and_rests(&mut host, "place unscaled", |s| s.unscaled = true);
    // Clip.
    assert_changed_and_rests(&mut host, "clip", |s| s.clip_width = 90.0);
    // Fade.
    assert_changed_and_rests(&mut host, "fade", |s| s.fade_top = 16.0);
    // Opacity.
    assert_changed_and_rests(&mut host, "opacity", |s| s.opacity = 0.5);
    // Painter order relative to instances (before_instance).
    assert_changed_and_rests(&mut host, "before_instance", |s| s.rect_before = true);
    // Surface count and order.
    assert_changed_and_rests(&mut host, "add second surface", |s| s.show_both = true);
    assert_changed_and_rests(&mut host, "swap surface order", |s| s.swap_order = true);
}

#[test]
fn composed_or_unrested_native_surface_frame_never_blocks_next_present() {
    let mut host = SurfaceHost::new();
    assert!(Presented::is_valid(&host.presented));

    // When surfaces_pending is true during settle, rests is false so Presented is invalidated even
    // though the window goes idle waiting for the pipeline build notification.
    let idle = Presented::settle(&mut host.presented, &host.rt, &host.config, false, None, false, false);
    assert!(idle && !Presented::is_valid(&host.presented), "unrested frame (e.g. surfaces_pending) invalidates Presented");

    // A composed frame clears stored surface stamps and never matches as unchanged.
    Presented::record(&mut host.presented, &host.rt, &host.config, true);
    let p = host.presented.as_ref().unwrap();
    assert!(p.surfaces.is_empty(), "composed frame clears recorded surface stamps");
    assert!(!p.same(&host.rt, &host.config), "composed frame never counts as same");
}

#[test]
fn presented_retains_capacity_across_idle_moving_idle_transitions() {
    let mut host = SurfaceHost::new();
    assert!(Presented::is_valid(&host.presented));
    let (inst_cap, inst_ptr, surf_cap, surf_ptr) = {
        let p = host.presented.as_ref().unwrap();
        assert!(!p.instances.is_empty() && !p.surfaces.is_empty());
        (p.instances.capacity(), p.instances.as_ptr() as usize, p.surfaces.capacity(), p.surfaces.as_ptr() as usize)
    };

    // Idle -> moving: invalidated (not resting, never matches), but keeps Vec allocations alive.
    let idle = Presented::settle(&mut host.presented, &host.rt, &host.config, true, None, true, false);
    assert!(!idle);
    assert!(!Presented::is_valid(&host.presented));
    {
        let p = host.presented.as_ref().expect("moving settle retains Presented allocation");
        assert!(p.instances.is_empty() && p.surfaces.is_empty());
        assert_eq!(p.instances.capacity(), inst_cap);
        assert_eq!(p.instances.as_ptr() as usize, inst_ptr);
        assert_eq!(p.surfaces.capacity(), surf_cap);
        assert_eq!(p.surfaces.as_ptr() as usize, surf_ptr);
        assert!(!p.same(&host.rt, &host.config));
        assert!(!p.unchanged(&host.rt, &host.config, false, None));
    }

    // Moving -> idle: reuses existing buffers with zero reallocation.
    let idle = Presented::settle(&mut host.presented, &host.rt, &host.config, false, None, true, false);
    assert!(idle && Presented::is_valid(&host.presented));
    {
        let p = host.presented.as_ref().unwrap();
        assert_eq!(p.instances.capacity(), inst_cap);
        assert_eq!(p.instances.as_ptr() as usize, inst_ptr);
        assert_eq!(p.surfaces.capacity(), surf_cap);
        assert_eq!(p.surfaces.as_ptr() as usize, surf_ptr);
        assert!(p.same(&host.rt, &host.config));
        assert!(p.unchanged(&host.rt, &host.config, false, None));
    }

    // Never-settled `None` stays `None` on a moving frame (zero eager allocation).
    let mut empty = None;
    assert!(!Presented::settle(&mut empty, &host.rt, &host.config, true, None, true, false));
    assert!(empty.is_none());
}

struct MaterialState {
    kind: crate::SystemMaterial,
    alt_key: bool,
    show: bool,
    show_second: bool,
    swap_order: bool,
    offset_x: f32,
    size: (f32, f32),
    radius: f32,
    continuous: bool,
    opacity: f32,
    tint_opacity: Option<f32>,
    zoom: f32,
    polls: u32,
    poll_changes: bool,
}

impl MaterialState {
    fn new() -> Self {
        Self {
            kind: crate::SystemMaterial::Glass,
            alt_key: false,
            show: true,
            show_second: false,
            swap_order: false,
            offset_x: 0.0,
            size: (200.0, 100.0),
            radius: 16.0,
            continuous: false,
            opacity: 1.0,
            tint_opacity: None,
            zoom: 1.0,
            polls: 0,
            poll_changes: false,
        }
    }
}

fn material_view(s: &MaterialState, cx: &mut Cx<MaterialState>) -> El {
    cx.zoom(s.zoom);
    let mut root = el().key("root").size(200.0, 100.0);
    if !s.show {
        return root;
    }
    let params = match s.tint_opacity {
        Some(a) => crate::MaterialParams::new().tint_opacity(a),
        None => crate::MaterialParams::new(),
    };
    let primary_key = if s.alt_key { "mat-alt" } else { "mat-a" };
    let mut primary = el()
        .key(primary_key)
        .absolute(s.offset_x, 0.0)
        .size(s.size.0, s.size.1)
        .radius(s.radius)
        .opacity(s.opacity)
        .system_material_with(s.kind, params);
    if s.continuous {
        primary = primary.continuous_corners();
    }
    if s.show_second {
        let secondary = el()
            .key("mat-b")
            .absolute(10.0, 10.0)
            .size(40.0, 20.0)
            .radius(6.0)
            .system_material(crate::SystemMaterial::Popover);
        if s.swap_order {
            root = root.child(secondary).child(primary);
        } else {
            root = root.child(primary).child(secondary);
        }
    } else {
        root = root.child(primary);
    }
    root
}

fn material_poll(s: &mut MaterialState, _: f64, tx: &mut Tx) -> bool {
    s.polls += 1;
    tx.wake_after(PERIOD);
    s.poll_changes
}

#[test]
fn presented_tracks_static_system_materials_and_detects_every_change() {
    let mut rt = Runtime::new(MaterialState::new(), material_view, (200.0, 100.0), Env::new(false, 2.0));
    rt.transparent = true;
    rt.paint.set_native_materials(true);
    rt.frame.set_test_clock(ManualClock::new(1.0 / crate::frame::clock::RESUME_STEP));
    rt.poll = Some(material_poll);
    let cfg = config();

    let mut presented = None;
    let mut presents = 0u32;
    let step_frame = |rt: &mut Runtime<MaterialState>, presented: &mut Option<Presented>, presents: &mut u32, quiet: bool| -> bool {
        rt.frame.test_clock_mut().unwrap().step();
        let animating = rt.frame(crate::frame::clock::RESUME_STEP);
        if quiet && presented.as_ref().is_some_and(|p| p.unchanged(rt, &cfg, animating, None)) {
            return false;
        }
        let idle = Presented::settle(presented, rt, &cfg, animating, None, true, false);
        assert!(idle && Presented::is_valid(presented));
        *presents += 1;
        true
    };

    assert!(step_frame(&mut rt, &mut presented, &mut presents, false));
    assert_eq!(rt.system_materials().len(), 1);
    assert!(rt.instances.is_empty(), "native material leaves interior empty (no fill instances)");

    // Repeated quiet timer wakes with unchanged material skip present even when poll returns true.
    for poll_changes in [false, true] {
        rt.state.poll_changes = poll_changes;
        let polls_before = rt.state.polls;
        for _ in 0..3 {
            let due = rt.wake_deadline().expect("timer armed");
            let clock = rt.frame.test_clock_mut().unwrap();
            clock.seek(clock.now().max(due));
            assert!(!step_frame(&mut rt, &mut presented, &mut presents, true));
        }
        assert_eq!(presents, 1);
        assert_eq!(rt.state.polls, polls_before + 3);
    }
    rt.state.poll_changes = false;

    let assert_changed = |rt: &mut Runtime<MaterialState>,
                          presented: &mut Option<Presented>,
                          presents: &mut u32,
                          label: &str,
                          mutate: fn(&mut MaterialState)| {
        let before = *presents;
        rt.update(|s, tx| {
            mutate(s);
            tx.instant();
        });
        assert!(step_frame(rt, presented, presents, true), "{label} must present even with empty instances");
        assert_eq!(*presents, before + 1);
        assert!(!step_frame(rt, presented, presents, true), "{label} rests on the next unchanged wake");
    };

    assert_changed(&mut rt, &mut presented, &mut presents, "position", |s| s.offset_x = 12.0);
    assert_changed(&mut rt, &mut presented, &mut presents, "size", |s| s.size = (160.0, 80.0));
    assert_changed(&mut rt, &mut presented, &mut presents, "radius", |s| s.radius = 8.0);
    assert_changed(&mut rt, &mut presented, &mut presents, "opacity", |s| s.opacity = 0.5);
    // Switch away from Glass (which always forces continuous corners) before testing the corner curve flag.
    assert_changed(&mut rt, &mut presented, &mut presents, "material kind", |s| s.kind = crate::SystemMaterial::Sidebar);
    assert_changed(&mut rt, &mut presented, &mut presents, "corner curve", |s| s.continuous = true);
    assert_changed(&mut rt, &mut presented, &mut presents, "owner node id", |s| s.alt_key = true);
    assert_changed(&mut rt, &mut presented, &mut presents, "params tint_opacity", |s| s.tint_opacity = Some(0.25));
    assert_changed(&mut rt, &mut presented, &mut presents, "add second material", |s| s.show_second = true);
    assert_changed(&mut rt, &mut presented, &mut presents, "swap material order", |s| s.swap_order = true);
    assert_changed(&mut rt, &mut presented, &mut presents, "unmount materials", |s| s.show = false);
    assert_changed(&mut rt, &mut presented, &mut presents, "remount material", |s| { s.show = true; s.show_second = false; });

    // Changing `window_scale` while holding `env.scale` (`window_scale * zoom`) constant still invalidates.
    rt.set_viewport((400.0, 200.0), 1.0);
    rt.update(|s, tx| { s.zoom = 2.0; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(rt.env.scale, 2.0);
    assert_eq!(rt.window_scale(), 1.0);
    assert!(!presented.as_ref().unwrap().same(&rt, &cfg), "window_scale change alters material points");

    // Invalidate and re-record retains `materials` Vec capacity; composed clears it.
    Presented::record(&mut presented, &rt, &cfg, false);
    let (cap, ptr) = {
        let p = presented.as_ref().unwrap();
        assert_eq!(p.materials.len(), 1);
        (p.materials.capacity(), p.materials.as_ptr() as usize)
    };
    Presented::invalidate(&mut presented);
    assert!(presented.as_ref().unwrap().materials.is_empty());
    assert_eq!(presented.as_ref().unwrap().materials.capacity(), cap);
    Presented::record(&mut presented, &rt, &cfg, false);
    let p = presented.as_ref().unwrap();
    assert_eq!(p.materials.capacity(), cap);
    assert_eq!(p.materials.as_ptr() as usize, ptr);
    Presented::record(&mut presented, &rt, &cfg, true);
    assert!(presented.as_ref().unwrap().materials.is_empty());
}

#[test]
fn presented_same_detects_single_draw_place_or_filter_change_on_shared_surface() {
    struct DualState {
        shared: NativeSurface,
        second_filter: crate::ImageFilter,
        second_anchor: [Align; 2],
        second_unscaled: bool,
    }
    fn view(s: &DualState, _: &mut Cx<DualState>) -> El {
        col()
            .size(200.0, 200.0)
            .child(el().key("a").size(80.0, 60.0).native_surface(&s.shared, SurfaceFit::Fit))
            .child(
                el().key("b")
                    .size(80.0, 60.0)
                    .native_surface(&s.shared, SurfaceFit::Fit)
                    .image_filter(s.second_filter)
                    .surface_anchor(s.second_anchor[0], s.second_anchor[1])
                    .surface_unscaled(s.second_unscaled),
            )
    }

    let shared = NativeSurface::new();
    shared.push_bytes(synthetic(16, 16, 7), 1).unwrap();
    let state = DualState {
        shared,
        second_filter: crate::ImageFilter::Linear,
        second_anchor: [Align::Center, Align::Center],
        second_unscaled: false,
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    let cfg = config();
    let mut presented = None;
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 2);
    assert_eq!(rt.surfaces[0].surface.key(), rt.surfaces[1].surface.key());
    Presented::record(&mut presented, &rt, &cfg, false);
    assert!(presented.as_ref().unwrap().same(&rt, &cfg));

    let assert_only_second_changes =
        |rt: &mut Runtime<DualState>, presented: &mut Option<Presented>, label: &str, mutate: fn(&mut DualState)| {
            rt.update(|s, tx| {
                mutate(s);
                tx.instant();
            });
            rt.frame(0.0);
            assert!(!presented.as_ref().unwrap().same(rt, &cfg), "{label} must invalidate skip-unchanged stamp");
            assert_eq!(rt.surfaces[0].place, crate::SurfacePlace::CENTRED, "{label} must not alter sibling place");
            assert_eq!(rt.surfaces[0].filter, crate::ImageFilter::Linear, "{label} must not alter sibling filter");
            Presented::record(presented, rt, &cfg, false);
            rt.frame(0.0);
            assert!(presented.as_ref().unwrap().same(rt, &cfg), "{label} must settle on next identical frame");
        };

    assert_only_second_changes(&mut rt, &mut presented, "second draw filter", |s| {
        s.second_filter = crate::ImageFilter::Nearest;
    });
    assert_only_second_changes(&mut rt, &mut presented, "second draw anchor", |s| {
        s.second_anchor = [Align::Start, Align::End];
    });
    assert_only_second_changes(&mut rt, &mut presented, "second draw unscaled", |s| {
        s.second_unscaled = true;
    });
}

const SHADER_TEST_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
"#;

#[test]
fn presented_rejects_same_instances_with_new_swap_alpha_corners_pixels_shader_fade_or_callbacks() {
    struct GuardState {
        px: crate::Pixels,
        fade_alt: bool,
        clocked_shader: bool,
        static_shader: Option<f32>,
        mask_alpha: Option<f32>,
        motion_dx: f32,
    }

    fn view(s: &GuardState, _: &mut Cx<GuardState>) -> El {
        let stops: &[(f32, f32)] = if s.fade_alt {
            &[(0.25, 0.40), (0.5, 0.70), (0.75, 0.90)]
        } else {
            &[(0.25, 0.16), (0.5, 0.50), (0.75, 0.84)]
        };
        let mut root = col()
            .key("root")
            .size(200.0, 120.0)
            .child(el().key("img").size(16.0, 16.0).pixels(&s.px))
            .child(
                col()
                    .key("fade-list")
                    .size(160.0, 32.0)
                    .scroll(crate::ScrollSpec::default())
                    .scroll_fade(crate::ScrollFade::feather(16.0).stops(stops))
                    .child(el().key("fade-row").size(160.0, 64.0).fill(Color::WHITE)),
            );
        if s.clocked_shader {
            root = root.child(
                el().key("clocked-sh")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .shader(crate::ElementShader::new(SHADER_TEST_WGSL).with_clock()),
            );
        } else if let Some(u) = s.static_shader {
            root = root.child(
                el().key("static-sh")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .shader(crate::ElementShader::new(SHADER_TEST_WGSL).uniform_f32(u)),
            );
        }
        if let Some(a) = s.mask_alpha {
            root = root.child(
                el().key("masked")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .mask_linear(0.0, [(0.0, a), (1.0, 1.0)]),
            );
        }
        if s.motion_dx > 0.0 {
            root = root.child(
                el().key("blurred")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .motion_blur(crate::MotionBlur::shutter(s.motion_dx, 0.0)),
            );
        }
        root
    }

    let red = [255u8, 0, 0, 255].repeat(16 * 16);
    let px = crate::Pixels::from_rgba(16, 16, red);
    let mut rt = Runtime::new(
        GuardState {
            px: px.clone(),
            fade_alt: false,
            clocked_shader: false,
            static_shader: None,
            mask_alpha: None,
            motion_dx: 0.0,
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    for p in 0..rt.core().images.pages.len() {
        rt.core_mut().images.drain_page_uploads(p, false, |_, _, _, _, _| {});
    }

    let cfg = config();
    let surf1 = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };
    let mut presented = None;
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None));

    // 1. Same-sized, same-format new swap generation MUST draw.
    let surf2 = PresentedSurface { swap: 2, ..surf1 };
    assert!(!presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf2), "new swap gen must draw");
    assert!(!presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf2, false, None));

    // 2. Changed alpha_mode, straight-alpha pass, or Wayland CSD corner radius MUST draw.
    let mut pre_cfg = cfg.clone();
    pre_cfg.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
    assert!(!presented.as_ref().unwrap().same_surface(rt.core(), &pre_cfg, surf1), "alpha_mode change must draw");
    assert!(
        !presented.as_ref().unwrap().same_surface(rt.core(), &cfg, PresentedSurface { has_alpha: true, ..surf1 }),
        "straight-alpha pass change must draw",
    );
    assert!(
        !presented.as_ref().unwrap().same_surface(rt.core(), &cfg, PresentedSurface { corners: 12.0, ..surf1 }),
        "CSD corner radius change must draw",
    );
    assert!(
        presented.as_ref().unwrap().same_surface(rt.core(), &cfg, PresentedSurface { corners: -0.0, ..surf1 }),
        "signed zero corner radius normalizes identically",
    );

    // 3. Mutated Pixels (even BEFORE build/refresh runs) MUST draw via all_shown_current().
    let green = [0u8, 255, 0, 255].repeat(16 * 16);
    px.set(16, 16, green);
    assert!(
        !presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1),
        "mutated Pixels with identical instances must draw",
    );
    rt.frame(0.0);
    // Still dirty on page before upload drain -> MUST draw!
    assert!(
        !presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1),
        "dirty image page must draw",
    );
    for p in 0..rt.core().images.pages.len() {
        rt.core_mut().images.drain_page_uploads(p, false, |_, _, _, _, _| {});
    }
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None));

    // 4. Pending frame capture, subtree capture, and after_presented callbacks MUST draw.
    rt.update(|_, tx| {
        tx.capture_frame(|_: &mut GuardState, _, _| {});
    });
    assert!(!presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None));
    assert!(!rt.core_mut().take_frame_captures().is_empty());
    assert!(presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None));

    rt.update(|_, tx| {
        tx.capture_subtree("root", |_: &mut GuardState, _, _| {});
    });
    assert!(!presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None));
    assert!(!rt.core_mut().take_subtree_captures().is_empty());
    assert!(presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None));

    rt.update(|_, tx| {
        tx.after_presented(|_: &mut GuardState, _, _| {});
    });
    assert!(!presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None));
    assert!(!rt.core_mut().take_after_presented().is_empty());
    assert!(presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None));

    // 5. Independent paint state: changing ScrollFade::stops with byte-identical instances MUST draw.
    let before_inst = bytemuck::cast_slice::<_, u8>(&rt.instances).to_vec();
    let before_stops = rt.fade_stops();
    rt.update(|s, tx| {
        s.fade_alt = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert_ne!(rt.fade_stops(), before_stops, "ScrollFade::stops must update global fade_stops");
    assert_eq!(bytemuck::cast_slice::<_, u8>(&rt.instances), before_inst.as_slice(), "instances remain byte-identical");
    assert!(
        !presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1),
        "changed fade_stops with byte-identical instances must draw",
    );
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1));

    // 6. Clocked El::shader MUST NEVER match unchanged, even if instances match and animating=false.
    rt.update(|s, tx| {
        s.clocked_shader = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.core().paint.shader_clocks_active());
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(
        !presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1),
        "clocked shader must never count as same",
    );
    assert!(
        !presented.as_ref().unwrap().unchanged_surface(rt.core(), &cfg, surf1, false, None),
        "clocked shader must never skip present",
    );

    // 7. Static El::shader uniform, LayerMaskDraw, and LayerMotionBlurDraw changes MUST draw.
    rt.update(|s, tx| {
        s.clocked_shader = false;
        s.static_shader = Some(0.25);
        s.mask_alpha = Some(0.1);
        s.motion_dx = 8.0;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(rt.core().element_shaders().len(), 1);
    assert_eq!(rt.core().layer_masks().len(), 1);
    assert_eq!(rt.core().layer_motion_blurs().len(), 1);
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1));

    rt.update(|s, tx| { s.static_shader = Some(0.75); tx.instant(); });
    rt.frame(0.0);
    assert!(!presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1), "static shader uniform change must draw");
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);

    rt.update(|s, tx| { s.mask_alpha = Some(0.5); tx.instant(); });
    rt.frame(0.0);
    assert!(!presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1), "layer mask change must draw");
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);

    rt.update(|s, tx| { s.motion_dx = 16.0; tx.instant(); });
    rt.frame(0.0);
    assert!(!presented.as_ref().unwrap().same_surface(rt.core(), &cfg, surf1), "motion blur change must draw");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn resting_app_runtime_eligible_fails_closed_for_native_effects_retained_and_passive_rev() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct St {
        surface: Option<NativeSurface>,
        native_view: Option<crate::NativeView>,
        material: bool,
        shader: bool,
        mask: bool,
        motion_blur: bool,
        retained: bool,
        passive_rev: Option<Rc<Cell<u64>>>,
    }

    fn view(s: &St, _: &mut Cx<St>) -> El {
        let mut root = col().key("root").size(160.0, 100.0).fill(Color::BLACK);
        if let Some(surf) = &s.surface {
            root = root.child(el().key("surf").size(40.0, 40.0).native_surface(surf, SurfaceFit::Fit));
        }
        if let Some(nv) = &s.native_view {
            root = root.child(el().key("nv").size(40.0, 40.0).native_view(nv));
        }
        if s.material {
            root = root.child(el().key("mat").size(40.0, 40.0).system_material(crate::SystemMaterial::Glass));
        }
        if s.shader {
            root = root.child(
                el().key("sh").size(40.0, 40.0).fill(Color::WHITE).shader(crate::ElementShader::new(SHADER_TEST_WGSL)),
            );
        }
        if s.mask {
            root = root.child(
                el().key("msk").size(40.0, 40.0).fill(Color::WHITE).mask_linear(0.0, [(0.0, 0.0), (1.0, 1.0)]),
            );
        }
        if s.motion_blur {
            root = root.child(
                el().key("mb").size(40.0, 40.0).fill(Color::WHITE).motion_blur(crate::MotionBlur::shutter(6.0, 0.0)),
            );
        }
        if s.retained {
            root = root.child(
                el().key("ret")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .retained_layer(crate::RetainedLayerSpec::new(crate::RetainedLayerId(1))),
            );
        }
        if let Some(rev) = &s.passive_rev {
            let rev_c = Rc::clone(rev);
            root = root.child(
                el().key("pas")
                    .size(40.0, 20.0)
                    .shape_with_rev(Rc::clone(rev), move |_, _, shape| {
                        let w = (rev_c.get() as f32 + 1.0) * 4.0;
                        shape.rect([0.0, 0.0, w, 10.0], Color::WHITE)
                    }),
            );
        }
        root
    }

    let make = |s: St| {
        let mut rt = Runtime::new(s, view, (160.0, 100.0), Env::new(true, 1.0));
        rt.set_live_visible(true);
        rt.frame(0.0);
        rt
    };

    let base = || St {
        surface: None,
        native_view: None,
        material: false,
        shader: false,
        mask: false,
        motion_blur: false,
        retained: false,
        passive_rev: None,
    };

    // Clean resting UI is eligible.
    let mut clean = make(base());
    assert!(resting_app_runtime_eligible(clean.core()));

    // Not live_visible -> ineligible.
    clean.set_live_visible(false);
    assert!(!resting_app_runtime_eligible(clean.core()));
    clean.set_live_visible(true);
    assert!(resting_app_runtime_eligible(clean.core()));

    // Queued input -> ineligible.
    clean.update(|_, tx| tx.send_key(crate::KeyEvent { key: crate::Key::Tab, mods: crate::Mods::default() }));
    assert!(!resting_app_runtime_eligible(clean.core()));

    // Native surface, native view, system material, shader, mask, motion blur, retained layer -> all ineligible.
    let surf = NativeSurface::new();
    surf.push_bytes(synthetic(8, 8, 1), 1).unwrap();
    assert!(!resting_app_runtime_eligible(make(St { surface: Some(surf), ..base() }).core()));
    assert!(!resting_app_runtime_eligible(make(St { native_view: Some(crate::NativeView::new()), ..base() }).core()));
    assert!(!resting_app_runtime_eligible(make(St { material: true, ..base() }).core()));
    assert!(!resting_app_runtime_eligible(make(St { shader: true, ..base() }).core()));
    assert!(!resting_app_runtime_eligible(make(St { mask: true, ..base() }).core()));
    assert!(!resting_app_runtime_eligible(make(St { motion_blur: true, ..base() }).core()));
    assert!(!resting_app_runtime_eligible(make(St { retained: true, ..base() }).core()));

    // Clean passive rev is eligible until bumped; bumping it immediately fails closed.
    let rev = Rc::new(Cell::new(1u64));
    let pas = make(St { passive_rev: Some(Rc::clone(&rev)), ..base() });
    assert!(resting_app_runtime_eligible(pas.core()));
    rev.set(2);
    assert!(!resting_app_runtime_eligible(pas.core()), "dirty passive shape rev must fail closed");
}