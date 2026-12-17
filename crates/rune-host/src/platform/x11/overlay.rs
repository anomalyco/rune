//! X11 input SHAPE regions executed directly on the window's originating `XConnection`.
//!
//! The visual surface stays intact; only pointer ownership changes. An override-redirect window
//! gets no focus from the window manager, so an overlay that may take keys (`KeyPolicy::OnDemand`)
//! sets the input focus itself.

use crate::input::pointer_observer::FollowMode;
use winit::platform::x11::{self as rw_x11, WindowExtX11, X11ConnectionHandle};
use rune_x11::xproto::Rectangle;

thread_local! {
    static SHOWN: std::cell::RefCell<Vec<(u32, crate::OverlayLevel)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[doc(hidden)] pub struct InputWindow {
    watch: std::cell::RefCell<Option<crate::platform::x11::pointer::MouseWatch>>,
    wake: Option<crate::Waker>,
    visible: std::cell::Cell<bool>,
    follow: std::cell::Cell<FollowMode>,
    #[doc(hidden)] pub input: std::cell::Cell<crate::OverlayInput>,
    keys: crate::KeyPolicy,
    conn: X11ConnectionHandle,
    window: u32,
    #[doc(hidden)] pub last: Option<Vec<(i16, i16, u16, u16)>>,
    scratch: Vec<(i16, i16, u16, u16)>,
}

impl InputWindow {
    pub fn show(&self, level: crate::OverlayLevel) {
        self.visible.set(true);
        self.refresh_watch();
        let windows = SHOWN.with(|shown| {
            let mut shown = shown.borrow_mut();
            shown.retain(|(id, _)| *id != self.window);
            shown.push((self.window, level));
            shown.clone()
        });
        let mut order = Vec::with_capacity(windows.len());
        for level in [
            crate::OverlayLevel::Status,
            crate::OverlayLevel::AboveStatus,
            crate::OverlayLevel::AboveOverlays,
        ] {
            for &(id, at) in &windows {
                if at == level {
                    order.push(id);
                }
            }
        }
        self.conn.raise_windows_in_order(&order);
    }

    pub fn hide(&self) {
        self.visible.set(false);
        self.watch.borrow_mut().take();
        SHOWN.with(|shown| shown.borrow_mut().retain(|(id, _)| *id != self.window));
    }

    pub fn new(
        window: &winit::window::Window,
        wake: Option<crate::Waker>,
        input: crate::OverlayInput,
        follow: FollowMode,
        keys: crate::KeyPolicy,
    ) -> Option<Self> {
        let id = window.x11_window_id()?;
        let conn = window.x11_connection_handle()?;
        if !window.has_x11_shape_extension() {
            return None;
        }
        Some(Self {
            conn,
            window: id,
            last: None,
            scratch: Vec::new(),
            watch: std::cell::RefCell::default(),
            wake,
            visible: std::cell::Cell::new(false),
            follow: std::cell::Cell::new(follow),
            input: std::cell::Cell::new(input),
            keys,
        })
    }

    /// Gives the shown window the keyboard focus, for `request_keys` or a click, as the macOS
    /// panel takes it. Focus reverts to the root window when it hides, for the window manager to
    /// hand on. False when its policy takes no keys or the server refused (not yet mapped).
    pub fn request_keys(&self) -> bool {
        if !self.visible.get() || !crate::overlay::keys::can_take_keys(self.keys) {
            return false;
        }
        self.conn.set_input_focus(self.window)
    }

    fn continuous_click_through(&self) -> bool {
        self.input.get() == crate::OverlayInput::None && self.follow.get() == FollowMode::Continuous
    }

    pub fn global_pointer(&self) -> crate::OverlaySupport {
        if self.input.get() != crate::OverlayInput::Regions && !self.follow.get().is_active() {
            return crate::OverlaySupport::Supported;
        }
        if self.watch.borrow().as_ref().is_some_and(|w| w.supported()) {
            crate::OverlaySupport::Supported
        } else {
            crate::OverlaySupport::Failed
        }
    }

    pub fn set_follow_mode(&self, follow: FollowMode) {
        self.follow.set(follow);
        self.refresh_watch();
    }

    fn refresh_watch(&self) {
        if self.visible.get()
            && (self.input.get() == crate::OverlayInput::Regions || self.follow.get().is_active())
        {
            if self.watch.borrow().is_none() {
                *self.watch.borrow_mut() =
                    crate::platform::x11::pointer::MouseWatch::new(self.wake.clone());
            }
            self.update_geometry();
        } else {
            self.watch.borrow_mut().take();
        }
    }

    pub fn update_geometry(&self) {
        let watch = self.watch.borrow();
        let Some(watch) = watch.as_ref() else { return };
        let follow = self.follow.get();
        if self.continuous_click_through() {
            watch.geometry([0, 0, 0, 0], follow);
            return;
        }
        if let Some((rx, ry, w, h)) = self.conn.root_geometry(self.window) {
            watch.geometry([rx, ry, rx + w as i32, ry + h as i32], follow);
        }
    }

    pub fn set_input(&mut self, input: crate::OverlayInput) {
        self.input.set(input);
        self.refresh_watch();
        self.last = None;
        match input {
            crate::OverlayInput::All => {
                let _ = self.conn.set_input_shape_rects(self.window, None);
            }
            crate::OverlayInput::None => self.regions(&[], 1.0),
            _ => {}
        }
    }

    pub fn take_pointer(&self, scale: f32) -> Option<(Option<(f32, f32)>, (i32, i32))> {
        let desktop = self.watch.borrow().as_ref()?.take()?;
        if self.continuous_click_through() {
            return Some((None, desktop));
        }
        let (rx, ry) = self.conn.root_origin(self.window)?;
        Some((
            Some(((desktop.0 - rx) as f32 / scale, (desktop.1 - ry) as f32 / scale)),
            desktop,
        ))
    }

    pub fn regions(&mut self, rects: &[[f32; 4]], scale: f32) {
        let mapped = || {
            rects
                .iter()
                .filter_map(|r| x11_input_rect(r, scale))
                .map(|r| (r.x, r.y, r.width, r.height))
        };
        if self.last.as_ref().is_some_and(|last| mapped().eq(last.iter().copied())) {
            return;
        }
        self.scratch.clear();
        self.scratch.extend(mapped());
        if self.conn.set_input_shape_rects(self.window, Some(&self.scratch)) {
            std::mem::swap(self.last.get_or_insert_with(Vec::new), &mut self.scratch);
        }
    }
}

#[doc(hidden)] pub fn x11_input_rect(r: &[f32; 4], scale: f32) -> Option<Rectangle> {
    if r.iter().any(|v| v.is_nan()) || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let x = (r[0] * scale).floor().max(0.0).min(f32::from(i16::MAX)) as i16;
    let y = (r[1] * scale).floor().max(0.0).min(f32::from(i16::MAX)) as i16;
    let width = ((r[2] * scale).ceil() - f32::from(x)).clamp(0.0, f32::from(u16::MAX)) as u16;
    let height = ((r[3] * scale).ceil() - f32::from(y)).clamp(0.0, f32::from(u16::MAX)) as u16;
    (width > 0 && height > 0).then_some(Rectangle { x, y, width, height })
}

impl Drop for InputWindow {
    fn drop(&mut self) {
        self.hide();
    }
}

#[doc(hidden)] pub fn pointer_position() -> Option<(i32, i32)> {
    rw_x11::x11_query_root_pointer()
}

#[doc(hidden)] pub fn output_crtc(output: u32) -> Option<u32> {
    rw_x11::x11_randr_output_crtc(output)
}
