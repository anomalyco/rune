#![forbid(unsafe_code)]
//! Minimal flat-core runtime entry point for lean `rune` builds.
//!
//! Mirrors the full runtime's [`AppSpec`] literal layout and [`run`] entry point with
//! type-erased state, driving one desktop window through `FlatScene`, `SpringTable`,
//! `FlatLayoutText`, and `FlatGpu`.

mod gpu_pass;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod layout_text;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod scene;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod spring;

use std::any::Any;

use rune_core::Waker;
use rune_el::runtime::CxCore;
use rune_el::{Cx, El, KeyEvent, Tx};

/// Application specification matching the full runtime's `AppSpec<S>` literal shape.
pub struct AppSpec<S: 'static> {
    pub title: &'static str,
    pub size: (f32, f32),
    /// The smallest window the user can resize to, in points.
    pub min_size: Option<(f32, f32)>,
    /// Stateless initial-state constructor.
    pub init: fn() -> S,
    pub view: fn(&S, &mut Cx<S>) -> El,
    /// Named states for snapshots (ignored by the lean flat-core runner).
    #[allow(clippy::type_complexity)]
    pub scenes: &'static [(&'static str, fn(&mut S))],
    /// Custom font files (ignored by the lean flat-core runner, which uses OS fonts).
    pub fonts: &'static [&'static [u8]],
    pub families: (&'static str, &'static str),
    /// Startup callback (ignored by the lean flat-core runner).
    pub setup: Option<fn(&mut S, Waker)>,
    /// Per-frame poll callback (ignored by the lean flat-core runner).
    pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    /// Unhandled-key callback (ignored by the lean flat-core runner).
    pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
}

impl<S: 'static> AppSpec<S> {
    /// The required parts; everything else at its default.
    pub fn new(
        title: &'static str,
        size: (f32, f32),
        init: fn() -> S,
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> Self {
        Self {
            title,
            size,
            min_size: None,
            init,
            view,
            scenes: &[],
            fonts: &[],
            families: ("Inter", "ui-monospace"),
            setup: None,
            poll: None,
            on_key: None,
        }
    }
}

type ViewFn = Box<dyn Fn(&dyn Any, CxCore) -> El>;

/// Runs `spec` in a single-window flat-core event loop, erasing `S` before entering the loop.
pub fn run<S: 'static>(spec: AppSpec<S>) {
    let state: Box<dyn Any> = Box::new((spec.init)());
    let view_fn = spec.view;
    let view: ViewFn = Box::new(move |any, core| {
        let Some(s) = any.downcast_ref::<S>() else {
            return rune_el::el();
        };
        let mut typed = Cx::from_core(core);
        (view_fn)(s, &mut typed)
    });
    let _ = (
        spec.scenes,
        spec.fonts,
        spec.families,
        spec.setup,
        spec.poll,
        spec.on_key,
    );
    run_erased(spec.title, spec.size, spec.min_size, state, view);
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
fn run_erased(
    title: &'static str,
    size: (f32, f32),
    min_size: Option<(f32, f32)>,
    state: Box<dyn Any>,
    view: ViewFn,
) {
    let _ = (title, size, min_size, state, view);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use native::run_erased;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod native {
    use std::any::Any;
    use std::mem;
    use std::sync::Arc;

    use rune_core::machine::Effects;
    use rune_core::time::{Instant, now};
    use rune_el::Tx;
    use rune_el::runtime::{CxCore, Env, ViewportMetrics};
    use rune_el::states::States;
    use rune_window::application::ApplicationHandler;
    use rune_window::dpi::LogicalSize;
    use rune_window::event::{ElementState, MouseButton, WindowEvent};
    use rune_window::event_loop::{ActiveEventLoop, EventLoop};
    use rune_window::keyboard::{Key, ModifiersState, NamedKey};
    use rune_window::window::{Window, WindowId};

    use super::ViewFn;
    use super::gpu_pass::FlatGpu;
    use super::layout_text::{ATLAS_INIT_ROWS, DrawList, FlatLayoutText};
    use super::scene::{FlatScene, NO_NODE};
    use super::spring::SpringTable;

    pub(super) fn run_erased(
        title: &'static str,
        size: (f32, f32),
        min_size: Option<(f32, f32)>,
        state: Box<dyn Any>,
        view: ViewFn,
    ) {
        let Ok(event_loop) = EventLoop::new() else {
            return;
        };
        let launch = LaunchSpec {
            title,
            size,
            min_size,
            payload: AppPayload { state, view },
        };
        let mut app = FlatApp {
            state: State::Pending(Box::new(launch)),
        };
        event_loop.run_app(&mut app).ok();
    }

    struct AppPayload {
        state: Box<dyn Any>,
        view: ViewFn,
    }

    struct LaunchSpec {
        title: &'static str,
        size: (f32, f32),
        min_size: Option<(f32, f32)>,
        payload: AppPayload,
    }

    enum State {
        Pending(Box<LaunchSpec>),
        CreatingWindow(AppPayload),
        InitializingGpu(Arc<Window>, [u32; 2], f32, AppPayload),
        Ready(Box<Ready>),
        Closed,
    }

    enum Event {
        Resumed,
        WindowCreated(Arc<Window>, [u32; 2], f64),
        GpuReady(Box<FlatGpu>),
        InitFailed,
        Window(WindowEvent, Option<[u32; 2]>),
    }

    enum Effect {
        CreateWindow(&'static str, (f32, f32), Option<(f32, f32)>),
        InitGpu(Arc<Window>, u32, u32),
        HandleWindowEvent(WindowEvent, Option<[u32; 2]>),
        ResizeGpu(u32, u32),
        Redraw,
        RequestRedraw,
        Exit,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FrameSync {
        Clean,
        PaintOnly,
        Rebuild,
    }

    fn step(state: &mut State, event: Event) -> Effects<Effect> {
        match mem::replace(state, State::Closed) {
            State::Pending(spec) => match event {
                Event::Resumed => {
                    let LaunchSpec {
                        title,
                        size,
                        min_size,
                        payload,
                    } = *spec;
                    *state = State::CreatingWindow(payload);
                    Effects::one(Effect::CreateWindow(title, size, min_size))
                }
                _ => {
                    *state = State::Pending(spec);
                    Effects::none()
                }
            },
            State::CreatingWindow(payload) => match event {
                Event::WindowCreated(window, phys, scale) => {
                    let (pw, ph) = (phys[0].max(1), phys[1].max(1));
                    let sc = sanitize_scale(scale);
                    *state = State::InitializingGpu(Arc::clone(&window), [pw, ph], sc, payload);
                    Effects::one(Effect::InitGpu(window, pw, ph))
                }
                Event::InitFailed => Effects::one(Effect::Exit),
                _ => {
                    *state = State::CreatingWindow(payload);
                    Effects::none()
                }
            },
            State::InitializingGpu(window, phys, scale, payload) => match event {
                Event::GpuReady(gpu) => {
                    *state = State::Ready(Box::new(Ready::new(window, *gpu, payload, phys, scale)));
                    Effects::one(Effect::RequestRedraw)
                }
                Event::InitFailed => Effects::one(Effect::Exit),
                _ => {
                    *state = State::InitializingGpu(window, phys, scale, payload);
                    Effects::none()
                }
            },
            State::Ready(app) => match event {
                Event::Window(WindowEvent::CloseRequested, _) => Effects::one(Effect::Exit),
                Event::Window(ev, scale_inner_size) => {
                    *state = State::Ready(app);
                    Effects::one(Effect::HandleWindowEvent(ev, scale_inner_size))
                }
                _ => {
                    *state = State::Ready(app);
                    Effects::none()
                }
            },
            State::Closed => Effects::none(),
        }
    }

    struct FlatApp {
        state: State,
    }

    impl FlatApp {
        fn dispatch(&mut self, event_loop: &ActiveEventLoop, initial: Event) {
            let mut events = Effects::one(initial);
            while !events.is_empty() {
                for ev in mem::take(&mut events) {
                    let mut effects = step(&mut self.state, ev);
                    while !effects.is_empty() {
                        let mut next_effects = Effects::none();
                        for eff in mem::take(&mut effects) {
                            self.exec_effect(event_loop, eff, &mut events, &mut next_effects);
                        }
                        effects = next_effects;
                    }
                }
            }
        }

        fn exec_effect(
            &mut self,
            event_loop: &ActiveEventLoop,
            eff: Effect,
            events: &mut Effects<Event>,
            next_effects: &mut Effects<Effect>,
        ) {
            match eff {
                Effect::CreateWindow(title, size, min_size) => {
                    events.push(create_window(event_loop, title, size, min_size));
                }
                Effect::InitGpu(window, w, h) => {
                    let next = match FlatGpu::new(window, w, h, ATLAS_INIT_ROWS) {
                        Ok(gpu) => Event::GpuReady(Box::new(gpu)),
                        Err(_) => Event::InitFailed,
                    };
                    events.push(next);
                }
                Effect::HandleWindowEvent(ev, scale_inner_size) => {
                    if let State::Ready(app) = &mut self.state {
                        next_effects.extend(app.handle_event(ev, scale_inner_size));
                    }
                }
                Effect::ResizeGpu(w, h) => {
                    if let State::Ready(app) = &mut self.state {
                        app.gpu.resize(w, h);
                    }
                }
                Effect::Redraw => {
                    if let State::Ready(app) = &mut self.state
                        && app.redraw()
                    {
                        app.window.request_redraw();
                    }
                }
                Effect::RequestRedraw => {
                    if let State::Ready(app) = &mut self.state {
                        app.window.request_redraw();
                    }
                }
                Effect::Exit => event_loop.exit(),
            }
        }
    }

    impl ApplicationHandler for FlatApp {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            self.dispatch(event_loop, Event::Resumed);
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            let scale_inner_size = match &self.state {
                State::Ready(app) if id == app.window.id() => {
                    matches!(event, WindowEvent::ScaleFactorChanged { .. }).then(|| {
                        let sz = app.window.inner_size();
                        [sz.width, sz.height]
                    })
                }
                _ => return,
            };
            self.dispatch(event_loop, Event::Window(event, scale_inner_size));
        }
    }

    struct Ready {
        window: Arc<Window>,
        gpu: FlatGpu,
        state: Box<dyn Any>,
        view: ViewFn,
        scene: FlatScene,
        layout: FlatLayoutText,
        springs: SpringTable,
        draw: DrawList,
        phys: [u32; 2],
        scale: f32,
        cursor: Option<[f64; 2]>,
        hovered: Option<u64>,
        focused: Option<u64>,
        pressed: Option<u64>,
        modifiers: ModifiersState,
        sync: FrameSync,
        last_tick: Option<Instant>,
    }

    impl Ready {
        fn new(
            window: Arc<Window>,
            gpu: FlatGpu,
            payload: AppPayload,
            phys: [u32; 2],
            scale: f32,
        ) -> Self {
            Self {
                window,
                gpu,
                state: payload.state,
                view: payload.view,
                scene: FlatScene::default(),
                layout: FlatLayoutText::default(),
                springs: SpringTable::default(),
                draw: DrawList::default(),
                phys,
                scale,
                cursor: None,
                hovered: None,
                focused: None,
                pressed: None,
                modifiers: ModifiersState::empty(),
                sync: FrameSync::Rebuild,
                last_tick: None,
            }
        }

        fn cursor_pt(&self) -> Option<[f32; 2]> {
            self.cursor
                .map(|[x, y]| [x as f32 / self.scale, y as f32 / self.scale])
        }

        fn handle_event(
            &mut self,
            event: WindowEvent,
            scale_inner_size: Option<[u32; 2]>,
        ) -> Effects<Effect> {
            let mut effects = Effects::none();
            let mut request_redraw = false;
            match event {
                WindowEvent::Resized(sz) => {
                    request_redraw |= self.set_phys(sz.width, sz.height, &mut effects);
                }
                WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    let next = sanitize_scale(scale_factor);
                    if (next - self.scale).abs() > f32::EPSILON {
                        self.scale = next;
                        self.sync = FrameSync::Rebuild;
                        request_redraw = true;
                    }
                    if let Some([w, h]) = scale_inner_size
                        && w > 0
                        && h > 0
                    {
                        request_redraw |= self.set_phys(w, h, &mut effects);
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.cursor = Some([position.x, position.y]);
                    if self.sync != FrameSync::Rebuild
                        && let Some(pt) = self.cursor_pt()
                    {
                        request_redraw = self.set_hovered(hit_hover(&self.scene, pt));
                    }
                }
                WindowEvent::CursorLeft { .. } => {
                    self.cursor = None;
                    request_redraw = self.set_hovered(None);
                }
                WindowEvent::MouseInput {
                    state,
                    button: MouseButton::Left,
                    ..
                } => {
                    request_redraw = self.on_left_mouse(state);
                }
                WindowEvent::ModifiersChanged(mods) => self.modifiers = mods.state(),
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed =>
                {
                    match &event.logical_key {
                        Key::Named(NamedKey::Tab) => {
                            self.rebuild_if_needed();
                            if self.sync != FrameSync::Rebuild {
                                let next = self
                                    .scene
                                    .cycle_focus(self.focused, self.modifiers.shift_key());
                                request_redraw = self.set_focused(next);
                            }
                        }
                        Key::Named(NamedKey::Enter | NamedKey::Space) if !event.repeat => {
                            request_redraw = self.activate_focused();
                        }
                        Key::Named(NamedKey::Escape) => {
                            request_redraw = self.set_focused(None);
                        }
                        _ => {}
                    }
                }
                WindowEvent::RedrawRequested => effects.push(Effect::Redraw),
                _ => {}
            }
            if request_redraw {
                effects.push(Effect::RequestRedraw);
            }
            effects
        }

        fn set_phys(&mut self, w: u32, h: u32, effects: &mut Effects<Effect>) -> bool {
            if self.phys == [w, h] {
                return false;
            }
            self.phys = [w, h];
            if w > 0 && h > 0 {
                self.sync = FrameSync::Rebuild;
                effects.push(Effect::ResizeGpu(w, h));
                true
            } else {
                false
            }
        }

        fn mark_paint(&mut self) {
            if self.sync == FrameSync::Clean {
                self.sync = FrameSync::PaintOnly;
            }
        }

        fn set_hovered(&mut self, next: Option<u64>) -> bool {
            if next == self.hovered {
                return false;
            }
            self.hovered = next;
            self.scene
                .sync_springs(&mut self.springs, self.hovered, self.focused);
            self.mark_paint();
            true
        }

        fn set_focused(&mut self, next: Option<u64>) -> bool {
            if next == self.focused {
                return false;
            }
            self.focused = next;
            self.scene
                .sync_springs(&mut self.springs, self.hovered, self.focused);
            self.mark_paint();
            true
        }

        fn refresh_hover(&mut self) -> bool {
            let next = self.cursor_pt().and_then(|pt| hit_hover(&self.scene, pt));
            if next == self.hovered {
                return false;
            }
            self.hovered = next;
            self.scene
                .sync_springs(&mut self.springs, self.hovered, self.focused);
            self.scene.apply_world_rects(&self.springs);
            true
        }

        fn rebuild_if_needed(&mut self) -> bool {
            if self.sync != FrameSync::Rebuild {
                return false;
            }
            let [pw, ph] = self.phys;
            if pw == 0 || ph == 0 {
                return false;
            }
            let vp = [pw as f32 / self.scale, ph as f32 / self.scale];
            let root = (self.view)(self.state.as_ref(), new_cx_core((vp[0], vp[1]), self.scale));
            self.scene.flatten(root);
            if let Some(id) = self.focused
                && !is_focusable_key(&self.scene, id)
            {
                self.focused = None;
            }
            if let Some(id) = self.pressed
                && !is_pressable_key(&self.scene, id)
            {
                self.pressed = None;
            }
            self.layout.layout(&mut self.scene, vp, self.scale);
            self.scene
                .sync_springs(&mut self.springs, self.hovered, self.focused);
            self.scene.apply_world_rects(&self.springs);
            self.refresh_hover();
            self.sync = FrameSync::PaintOnly;
            true
        }

        fn on_left_mouse(&mut self, state: ElementState) -> bool {
            self.rebuild_if_needed();
            if self.sync == FrameSync::Rebuild {
                if state == ElementState::Released {
                    self.pressed = None;
                }
                return false;
            }
            let hit = self.cursor_pt().and_then(|pt| self.scene.hit_pressable(pt));
            let key = hit.map(|i| self.scene.key_hash[i as usize]);
            match state {
                ElementState::Pressed => {
                    self.pressed = key;
                    let next = hit
                        .filter(|&i| {
                            let np = &self.scene.paint[i as usize];
                            !np.inert && np.focusable
                        })
                        .and(key);
                    self.set_focused(next)
                }
                ElementState::Released => {
                    if let Some(down) = self.pressed.take()
                        && key == Some(down)
                        && let Some(idx) = hit
                    {
                        return self.invoke_press(idx as usize);
                    }
                    false
                }
            }
        }

        fn activate_focused(&mut self) -> bool {
            self.rebuild_if_needed();
            if self.sync == FrameSync::Rebuild {
                return false;
            }
            let Some(id) = self.focused else {
                return false;
            };
            let Some(idx) = find_node(&self.scene, id) else {
                return self.set_focused(None);
            };
            let np = &self.scene.paint[idx];
            if np.inert || !np.focusable {
                return self.set_focused(None);
            }
            // Check `disabled` independently of focusability (ARIA-disabled controls keep focus
            // without firing `on_press`; matches `input/focus/keys.rs:591-595`).
            self.invoke_press(idx)
        }

        fn invoke_press(&mut self, idx: usize) -> bool {
            let np = &self.scene.paint[idx];
            if np.inert || np.disabled {
                return false;
            }
            let Some(handler) = self.scene.on_press[idx].clone() else {
                return false;
            };
            let mut tx = Tx::default();
            handler(States::one(self.state.as_mut()), &mut tx);
            self.sync = FrameSync::Rebuild;
            true
        }

        fn redraw(&mut self) -> bool {
            let [pw, ph] = self.phys;
            if pw == 0 || ph == 0 {
                return false;
            }
            let tick = now();
            let dt = self.last_tick.map_or(0.0, |p| {
                tick.saturating_duration_since(p).as_secs_f32().min(0.05)
            });
            let was_moving = self.last_tick.is_some();
            let did_rebuild = self.rebuild_if_needed();
            let moving = self.springs.advance(dt);
            self.scene.apply_world_rects(&self.springs);
            let hover_changed = (was_moving || moving) && self.refresh_hover();
            let still_moving = moving || (hover_changed && self.springs.advance(0.0));
            self.last_tick = still_moving.then_some(tick);
            let srgb = self.gpu.srgb_blend();
            self.layout
                .build_draw_list(&self.scene, self.scale, srgb, &mut self.draw);
            if self.layout.atlas.rows != self.gpu.atlas_rows() {
                self.gpu.recreate_atlas(self.layout.atlas.rows);
            }
            if let Some(rect) = self.layout.atlas.take_dirty_rect() {
                self.gpu.upload_atlas_dirty(&self.layout.atlas.pixels, rect);
            }
            let outcome = self.gpu.render(
                [pw as f32, ph as f32],
                &self.draw.rects,
                &self.draw.glyphs,
                &self.draw.styles,
                &self.draw.cmds,
            );
            self.sync = if outcome.presented() {
                FrameSync::Clean
            } else if did_rebuild || self.sync == FrameSync::Rebuild {
                FrameSync::Rebuild
            } else {
                FrameSync::PaintOnly
            };
            still_moving || outcome.should_retry()
        }
    }

    fn create_window(
        event_loop: &ActiveEventLoop,
        title: &'static str,
        size: (f32, f32),
        min_size: Option<(f32, f32)>,
    ) -> Event {
        let mut attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(LogicalSize::new(size.0.max(1.0), size.1.max(1.0)));
        if let Some((mw, mh)) = min_size {
            attrs = attrs.with_min_inner_size(LogicalSize::new(mw.max(1.0), mh.max(1.0)));
        }
        match event_loop.create_window(attrs) {
            Ok(win) => {
                let phys = win.inner_size();
                let scale = win.scale_factor();
                Event::WindowCreated(Arc::new(win), [phys.width, phys.height], scale)
            }
            Err(_) => Event::InitFailed,
        }
    }

    fn sanitize_scale(raw: f64) -> f32 {
        let s = raw as f32;
        if s.is_finite() && s > 0.0 { s } else { 1.0 }
    }

    fn find_node(scene: &FlatScene, id: u64) -> Option<usize> {
        scene.key_hash.iter().position(|&k| k == id)
    }

    /// Matches `FlatScene::cycle_focus` and `input/focus/query.rs:333` (`El::disabled` already
    /// clears `focusable`, while `El::aria_disabled` keeps focus and blocks press in
    /// `invoke_press` / `is_pressable_key`).
    fn is_focusable_key(scene: &FlatScene, id: u64) -> bool {
        find_node(scene, id).is_some_and(|i| !scene.paint[i].inert && scene.paint[i].focusable)
    }

    fn is_pressable_key(scene: &FlatScene, id: u64) -> bool {
        find_node(scene, id).is_some_and(|i| {
            let np = &scene.paint[i];
            !np.inert && !np.disabled && scene.on_press[i].is_some()
        })
    }

    fn hit_hover(scene: &FlatScene, pt: [f32; 2]) -> Option<u64> {
        let mut cur = scene.hit_test(pt)?;
        while cur != NO_NODE {
            let i = cur as usize;
            let np = &scene.paint[i];
            if np.inert || np.disabled {
                return None;
            }
            if np.hover_fill.is_some() || np.hover.a > 0.0 {
                return Some(scene.key_hash[i]);
            }
            cur = scene.parent[i];
        }
        None
    }

    macro_rules! cx_core_defaults {
        ($($k:ident: $v:expr),+ $(,)?; $($d:ident),+ $(,)?) => {
            CxCore { $($k: $v,)+ $($d: Default::default(),)+ }
        };
    }

    fn new_cx_core(window_size: (f32, f32), scale: f32) -> CxCore {
        cx_core_defaults!(
            env: Env::new(true, scale), system_text_scale: 1.0, double_click_interval: 0.5,
            window_focused: true, time_scale: 1.0, zoom: 1.0, window_size: window_size,
            viewport_metrics: ViewportMetrics::from_window_size(window_size);
            window_key, current_url, a11y_active, a11y_read, titlebar_inset, chrome, maximized,
            full_screen, has_native_menubar, app_menu_title, keep_awake, system_chrome,
            window_backdrop, window_backdrop_supported, renderer_kind, render_tier,
            gpu_adapter_info, caption_color, defaults, titlebar, system_accent, system_contrast,
            system_increased_contrast, large_content_viewer_enabled, system_reduced_transparency,
            system_bold_text, system_button_shapes, system_differentiate_without_color,
            system_invert_colors, system_scroll_bars, system_languages, system_hour_cycle,
            system_reduced_motion, pointer_locked, window_focused_read, pointer_mode,
            reduced_motion, window_size_read, caret, caret_read, wm_state, wm_state_read,
            primary_pointer, primary_pointer_read, app_drag_pointer, app_drag_read, safe_area,
            keyboard_inset, keyboard_inset_target, keyboard_inset_read, popup_fallback_open,
            keymap, edr_headroom, edr_headroom_read, shader_statuses, shader_status_reads,
            network_status, network_status_read, clock_generation, clock_generation_read,
            shortcuts_inhibit_status, shortcuts_inhibit_status_read, wall_now_ns, wall_wake,
            display_features, layout, layout_reads, provided
        )
    }
}
