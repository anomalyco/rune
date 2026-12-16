#![forbid(unsafe_code)]
//! Minimal flat-core runtime entry point for lean `rune` builds.
//!
//! Mirrors the full runtime's [`AppSpec`] literal layout and [`run`] entry point with
//! type-erased state, driving one native window through `FlatScene`, `SpringTable`,
//! `FlatLayoutText`, and `FlatGpu`.

mod gpu_pass;
#[cfg(not(target_arch = "wasm32"))]
mod layout_text;
#[cfg(not(target_arch = "wasm32"))]
mod scene;
#[cfg(not(target_arch = "wasm32"))]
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

type ViewFn = Box<dyn Fn(&dyn Any, &mut CxCore) -> El>;

/// Runs `spec` in a single-window flat-core event loop, erasing `S` before entering the loop.
pub fn run<S: 'static>(spec: AppSpec<S>) {
    let state: Box<dyn Any> = Box::new((spec.init)());
    let view_fn = spec.view;
    let view: ViewFn = Box::new(move |any, core| {
        let Some(s) = any.downcast_ref::<S>() else {
            return rune_el::el();
        };
        let mut typed = Cx::from_core(core.clone());
        let root = (view_fn)(s, &mut typed);
        core.absorb(typed.core);
        root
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

#[cfg(target_arch = "wasm32")]
fn run_erased(
    title: &'static str,
    size: (f32, f32),
    min_size: Option<(f32, f32)>,
    state: Box<dyn Any>,
    view: ViewFn,
) {
    let _ = (title, size, min_size, state, view);
}

#[cfg(not(target_arch = "wasm32"))]
use native::run_erased;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::any::Any;
    use std::sync::Arc;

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
        let mut app = FlatApp::Pending(Some((title, size, min_size, state, view)));
        event_loop.run_app(&mut app).ok();
    }

    type PendingArgs = (
        &'static str,
        (f32, f32),
        Option<(f32, f32)>,
        Box<dyn Any>,
        ViewFn,
    );

    enum FlatApp {
        Pending(Option<PendingArgs>),
        Ready(Box<Ready>),
        Failed,
    }

    struct Ready {
        window: Arc<Window>,
        gpu: FlatGpu,
        state: Box<dyn Any>,
        view: ViewFn,
        cx: CxCore,
        scene: FlatScene,
        layout: FlatLayoutText,
        springs: SpringTable,
        draw: DrawList,
        phys: [u32; 2],
        scale: f32,
        cursor: Option<[f32; 2]>,
        hovered: Option<u64>,
        focused: Option<u64>,
        pressed: Option<u64>,
        modifiers: ModifiersState,
        dirty: bool,
        last_tick: Option<Instant>,
    }

    impl ApplicationHandler for FlatApp {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let Self::Pending(slot) = self else { return };
            let Some((title, size, min_size, state, view)) = slot.take() else {
                return;
            };
            let mut attrs = Window::default_attributes()
                .with_title(title)
                .with_inner_size(LogicalSize::new(size.0.max(1.0), size.1.max(1.0)));
            if let Some((mw, mh)) = min_size {
                attrs = attrs.with_min_inner_size(LogicalSize::new(mw.max(1.0), mh.max(1.0)));
            }
            let Ok(win) = event_loop.create_window(attrs) else {
                *self = Self::Failed;
                event_loop.exit();
                return;
            };
            let window = Arc::new(win);
            let phys = window.inner_size();
            let scale = sanitize_scale(window.scale_factor());
            let (pw, ph) = (phys.width.max(1), phys.height.max(1));
            let Some(gpu) = FlatGpu::new(Arc::clone(&window), pw, ph, ATLAS_INIT_ROWS) else {
                *self = Self::Failed;
                event_loop.exit();
                return;
            };
            let cx = new_cx_core((pw as f32 / scale, ph as f32 / scale), scale);
            window.request_redraw();
            *self = Self::Ready(Box::new(Ready {
                window,
                gpu,
                state,
                view,
                cx,
                scene: FlatScene::default(),
                layout: FlatLayoutText::default(),
                springs: SpringTable::default(),
                draw: DrawList::default(),
                phys: [pw, ph],
                scale,
                cursor: None,
                hovered: None,
                focused: None,
                pressed: None,
                modifiers: ModifiersState::empty(),
                dirty: true,
                last_tick: None,
            }));
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            let Self::Ready(app) = self else { return };
            if id != app.window.id() {
                return;
            }
            match event {
                WindowEvent::CloseRequested => event_loop.exit(),
                WindowEvent::Resized(sz) => app.set_phys(sz.width, sz.height),
                WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    let next = sanitize_scale(scale_factor);
                    if (next - app.scale).abs() > f32::EPSILON {
                        app.scale = next;
                        app.mark_dirty();
                    }
                    let sz = app.window.inner_size();
                    if sz.width > 0 && sz.height > 0 {
                        app.set_phys(sz.width, sz.height);
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    let pt = [position.x as f32 / app.scale, position.y as f32 / app.scale];
                    app.cursor = Some(pt);
                    app.set_hovered(hit_hover(&app.scene, pt));
                }
                WindowEvent::CursorLeft { .. } => {
                    app.cursor = None;
                    app.set_hovered(None);
                }
                WindowEvent::MouseInput {
                    state,
                    button: MouseButton::Left,
                    ..
                } => {
                    app.on_left_mouse(state);
                }
                WindowEvent::ModifiersChanged(mods) => app.modifiers = mods.state(),
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed =>
                {
                    match &event.logical_key {
                        Key::Named(NamedKey::Tab) => {
                            let next = app
                                .scene
                                .cycle_focus(app.focused, app.modifiers.shift_key());
                            app.set_focused(next);
                        }
                        Key::Named(NamedKey::Enter | NamedKey::Space) if !event.repeat => {
                            if let Some(target) = app.focused {
                                app.activate(target);
                            }
                        }
                        Key::Named(NamedKey::Escape) => app.set_focused(None),
                        _ => {}
                    }
                }
                WindowEvent::RedrawRequested => app.redraw(),
                _ => {}
            }
        }
    }

    impl Ready {
        fn set_phys(&mut self, w: u32, h: u32) {
            if self.phys == [w, h] {
                return;
            }
            self.phys = [w, h];
            if w > 0 && h > 0 {
                self.gpu.resize(w, h);
                self.mark_dirty();
            }
        }

        fn mark_dirty(&mut self) {
            self.dirty = true;
            self.window.request_redraw();
        }

        fn set_hovered(&mut self, next: Option<u64>) {
            if next != self.hovered {
                self.hovered = next;
                self.scene
                    .sync_springs(&mut self.springs, self.hovered, self.focused);
                self.window.request_redraw();
            }
        }

        fn set_focused(&mut self, next: Option<u64>) {
            if next != self.focused {
                self.focused = next;
                self.scene
                    .sync_springs(&mut self.springs, self.hovered, self.focused);
                self.window.request_redraw();
            }
        }

        fn on_left_mouse(&mut self, state: ElementState) {
            let hit = self.cursor.and_then(|pt| self.scene.hit_pressable(pt));
            let key = hit.map(|i| self.scene.key_hash[i as usize]);
            match state {
                ElementState::Pressed => {
                    self.pressed = key;
                    self.set_focused(
                        hit.filter(|&i| self.scene.paint[i as usize].focusable)
                            .and(key),
                    );
                }
                ElementState::Released => {
                    if let Some(down) = self.pressed.take()
                        && key == Some(down)
                    {
                        self.activate(down);
                    }
                }
            }
        }

        fn activate(&mut self, id: u64) {
            let handler = self
                .scene
                .key_hash
                .iter()
                .position(|&k| k == id)
                .and_then(|i| self.scene.on_press[i].clone());
            if let Some(handler) = handler {
                let mut tx = Tx::default();
                handler(States::one(self.state.as_mut()), &mut tx);
                self.mark_dirty();
            }
        }

        fn redraw(&mut self) {
            let [pw, ph] = self.phys;
            if pw == 0 || ph == 0 {
                return;
            }
            let tick = now();
            let dt = self.last_tick.map_or(0.0, |p| {
                tick.saturating_duration_since(p).as_secs_f32().min(0.05)
            });
            if self.dirty {
                self.dirty = false;
                let vp = [pw as f32 / self.scale, ph as f32 / self.scale];
                self.cx.env.scale = self.scale;
                self.cx.set_window_size((vp[0], vp[1]));
                let root = (self.view)(self.state.as_ref(), &mut self.cx);
                self.scene.flatten(root);
                self.layout.layout(&mut self.scene, vp, self.scale);
                self.scene
                    .sync_springs(&mut self.springs, self.hovered, self.focused);
            }
            let moving = self.springs.advance(dt);
            self.last_tick = moving.then_some(tick);
            self.scene.apply_world_rects(&self.springs);
            let srgb = self.gpu.srgb_blend();
            self.layout
                .build_draw_list(&self.scene, self.scale, srgb, &mut self.draw);
            if self.layout.atlas.rows != self.gpu.atlas_rows() {
                self.gpu.recreate_atlas(self.layout.atlas.rows);
            }
            if let Some(rect) = self.layout.atlas.take_dirty_rect() {
                self.gpu.upload_atlas_dirty(&self.layout.atlas.pixels, rect);
            }
            let retry = self.gpu.render(
                [pw as f32, ph as f32],
                &self.draw.rects,
                &self.draw.glyphs,
                &self.draw.styles,
                &self.draw.cmds,
            );
            if moving || retry {
                self.window.request_redraw();
            }
        }
    }

    fn sanitize_scale(raw: f64) -> f32 {
        let s = raw as f32;
        if s.is_finite() && s > 0.0 { s } else { 1.0 }
    }

    fn hit_hover(scene: &FlatScene, pt: [f32; 2]) -> Option<u64> {
        let mut cur = scene.hit_test(pt)?;
        while cur != NO_NODE {
            let i = cur as usize;
            if !scene.paint[i].inert
                && (scene.paint[i].hover_fill.is_some() || scene.paint[i].hover.a > 0.0)
            {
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
