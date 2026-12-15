//! An embedded `LayerHost` drawing into a native window it does not own, by its raw handle, the
//! way an audio plugin's editor draws inside its host's window: here winit plays the host, owning
//! the window and the event loop, forwarding input, and driving frames on a timer.
//!
//! Run on Windows, Linux, or the BSDs:
//! `cargo run -p rune --example embed_window`

#![allow(unsafe_code)]

#[cfg(any(target_os = "windows", all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
extern crate rune_window as winit;

#[cfg(any(target_os = "windows", all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
mod desktop {
    use std::sync::Arc;
    use std::time::Duration;

    use rune::embed::LayerHost;
    use rune::{AppSpec, Cx, El, TextStyle, col, oklch, text};
    use winit::application::ApplicationHandler;
    use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
    use winit::window::{Window, WindowId};

    struct State {
        presses: u32,
        scroll: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .padding(24.0)
            .gap(12.0)
            .fill(oklch(0.18, 0.02, 265.0))
            .child(text("Embedded by raw window handle").font(TextStyle::new(20.0, 600.0)))
            .child(
                col()
                    .key("button")
                    .w(240.0)
                    .h(56.0)
                    .radius(12.0)
                    .center()
                    .fill(oklch(0.55, 0.15, 220.0))
                    .child(text(format!("Pressed {} times", s.presses)).font(TextStyle::new(15.0, 500.0)))
                    .on_press(|s: &mut State| s.presses += 1),
            )
            .child(text(format!("Wheel sum: {:.1}", s.scroll)).font(TextStyle::new(13.0, 400.0)))
    }

    fn spec() -> AppSpec<State> {
        AppSpec::new("embed_window", (480.0, 320.0), || State { presses: 0, scroll: 0.0 }, view)
    }

    #[derive(Default)]
    struct Host {
        // Declared BEFORE `window` so `LayerHost` (and its swapchain surface) always drops before
        // the host `Window` is destroyed, even on unwind.
        ui: Option<LayerHost<State>>,
        window: Option<Arc<Window>>,
        cursor: (f32, f32),
    }

    impl ApplicationHandler for Host {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            let attrs = Window::default_attributes()
                .with_title("embed_window")
                .with_inner_size(winit::dpi::LogicalSize::new(480.0, 320.0));
            let Ok(window) = el.create_window(attrs) else {
                el.exit();
                return;
            };
            let window = Arc::new(window);
            let scale = window.scale_factor() as f32;
            let size = window.inner_size().to_logical::<f32>(f64::from(scale));
            let (Ok(display), Ok(handle)) = (window.display_handle(), window.window_handle()) else {
                el.exit();
                return;
            };
            let spec = spec();
            let state = (spec.init)();
            // SAFETY: `window` is stored after `ui` on `Host` and outlives `ui`, and all calls run
            // on the winit UI thread.
            match unsafe {
                LayerHost::from_window_handle(
                    display.as_raw(),
                    handle.as_raw(),
                    &spec,
                    state,
                    (size.width, size.height),
                    scale,
                    true,
                    Arc::new(|| {}),
                )
            } {
                Ok(ui) => {
                    self.window = Some(window);
                    self.ui = Some(ui);
                }
                Err(e) => {
                    eprintln!("embed_window: {e}");
                    el.exit();
                    return;
                }
            }
            el.set_control_flow(ControlFlow::Poll);
        }

        fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            let (Some(ui), Some(window)) = (self.ui.as_mut(), self.window.as_ref()) else {
                return;
            };
            let scale = window.scale_factor() as f32;
            match event {
                WindowEvent::CloseRequested => {
                    self.ui = None;
                    self.window = None;
                    el.exit();
                }
                WindowEvent::Resized(px) => {
                    ui.resize((px.width as f32 / scale, px.height as f32 / scale), scale);
                }
                WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    let s = scale_factor as f32;
                    let px = window.inner_size();
                    ui.resize((px.width as f32 / s, px.height as f32 / s), s);
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.cursor = (position.x as f32 / scale, position.y as f32 / scale);
                    ui.runtime_mut().pointer_move(self.cursor.0, self.cursor.1);
                }
                WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
                    ElementState::Pressed => ui.runtime_mut().pointer_down(self.cursor.0, self.cursor.1),
                    ElementState::Released => ui.runtime_mut().pointer_up(self.cursor.0, self.cursor.1),
                },
                WindowEvent::MouseWheel { delta, .. } => {
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y * 32.0,
                        MouseScrollDelta::PixelDelta(pos) => pos.y as f32 / scale,
                    };
                    ui.runtime_mut().state.scroll += dy;
                    ui.runtime_mut().wheel(self.cursor.0, self.cursor.1, dy);
                }
                _ => {}
            }
        }

        fn about_to_wait(&mut self, _: &ActiveEventLoop) {
            if let Some(ui) = self.ui.as_mut() {
                ui.frame();
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    }

    pub fn run() -> Result<(), winit::error::EventLoopError> {
        EventLoop::new()?.run_app(&mut Host::default())
    }
}

#[cfg(any(target_os = "windows", all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
fn main() -> Result<(), winit::error::EventLoopError> {
    desktop::run()
}

#[cfg(not(any(target_os = "windows", all(unix, not(target_vendor = "apple"), not(target_os = "android")))))]
fn main() {
    eprintln!("embed_window is for Windows, Linux, and the BSDs; Apple uses LayerHost::from_core_animation_layer and Android uses LayerHost::from_native_window.");
}