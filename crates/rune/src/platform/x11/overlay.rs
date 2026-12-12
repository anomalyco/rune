//! X11 input SHAPE regions. The visual surface stays intact; only pointer ownership changes.
//! An override-redirect window gets no focus from the window manager, so an overlay that may take
//! keys (`KeyPolicy::OnDemand`) sets the input focus itself.

use crate::input::pointer_observer::FollowMode;
use x11rb::{connection::Connection, protocol::{shape::{ConnectionExt as _, SK, SO}, xproto::{ConnectionExt as _, ClipOrdering, ConfigureWindowAux, InputFocus, Rectangle, StackMode}}, rust_connection::RustConnection};

thread_local! {
    static SHOWN: std::cell::RefCell<Vec<(u32, crate::OverlayLevel)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) struct InputWindow {
    watch: std::cell::RefCell<Option<crate::platform::x11::pointer::MouseWatch>>,
    wake: Option<crate::Waker>,
    visible: std::cell::Cell<bool>,
    follow: std::cell::Cell<FollowMode>,
    input: std::cell::Cell<crate::OverlayInput>,
    keys: crate::KeyPolicy,
    connection: RustConnection,
    root: u32,
    window: u32,
    last: Option<Vec<Rectangle>>,
    scratch: Vec<Rectangle>,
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
        for level in [crate::OverlayLevel::Status, crate::OverlayLevel::AboveStatus, crate::OverlayLevel::AboveOverlays] {
            for (id, at) in &windows {
                if *at == level { self.connection.configure_window(*id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).ok(); }
            }
        }
        self.connection.flush().ok();
    }
    pub fn hide(&self) { self.visible.set(false); self.watch.borrow_mut().take(); SHOWN.with(|shown| shown.borrow_mut().retain(|(id, _)| *id != self.window)); }
    pub fn new(window: &winit::window::Window, wake: Option<crate::Waker>, input: crate::OverlayInput, follow: FollowMode, keys: crate::KeyPolicy) -> Option<Self> {
        let (id, _) = super::window_ids(window)?;
        let (connection, screen) = x11rb::connect(None).ok()?;
        let version = connection.shape_query_version().ok()?.reply().ok()?;
        if (version.major_version, version.minor_version) < (1, 1) { return None; }
        let root = connection.setup().roots.get(screen)?.root;
        Some(Self { connection, root, window: id, last: None, scratch: Vec::new(), watch: std::cell::RefCell::default(), wake, visible: std::cell::Cell::new(false), follow: std::cell::Cell::new(follow), input: std::cell::Cell::new(input), keys })
    }
    /// Gives the shown window the keyboard focus, for `request_keys` or a click, as the macOS
    /// panel takes it. Focus reverts to the root window when it hides, for the window manager to
    /// hand on. False when its policy takes no keys or the server refused (not yet mapped).
    pub fn request_keys(&self) -> bool {
        if !self.visible.get() || !crate::overlay::keys::can_take_keys(self.keys) { return false; }
        self.connection.set_input_focus(InputFocus::PARENT, self.window, x11rb::CURRENT_TIME).ok().and_then(|r| r.check().ok()).is_some()
    }
    fn continuous_click_through(&self) -> bool {
        self.input.get() == crate::OverlayInput::None && self.follow.get() == FollowMode::Continuous
    }
    pub fn global_pointer(&self) -> crate::OverlaySupport {
        if self.input.get() != crate::OverlayInput::Regions && !self.follow.get().is_active() { return crate::OverlaySupport::Supported; }
        if self.watch.borrow().as_ref().is_some_and(|w| w.supported()) { crate::OverlaySupport::Supported } else { crate::OverlaySupport::Failed }
    }
    pub fn set_follow_mode(&self, follow: FollowMode) { self.follow.set(follow); self.refresh_watch(); }
    fn refresh_watch(&self) {
        if self.visible.get() && (self.input.get() == crate::OverlayInput::Regions || self.follow.get().is_active()) {
            if self.watch.borrow().is_none() { *self.watch.borrow_mut() = crate::platform::x11::pointer::MouseWatch::new(self.wake.clone()); }
            self.update_geometry();
        } else { self.watch.borrow_mut().take(); }
    }
    pub fn update_geometry(&self) {
        let watch = self.watch.borrow();
        let Some(watch) = watch.as_ref() else { return };
        let follow = self.follow.get();
        if self.continuous_click_through() {
            watch.geometry([0, 0, 0, 0], follow);
            return;
        }
        if let Some(p) = self.connection.translate_coordinates(self.window, self.root, 0, 0).ok().and_then(|r| r.reply().ok())
            && let Some(g) = self.connection.get_geometry(self.window).ok().and_then(|r| r.reply().ok()) {
            watch.geometry([i32::from(p.dst_x), i32::from(p.dst_y), i32::from(p.dst_x) + i32::from(g.width), i32::from(p.dst_y) + i32::from(g.height)], follow);
        }
    }
    pub fn set_input(&mut self, input: crate::OverlayInput) {
        self.input.set(input);
        self.refresh_watch();
        self.last = None;
        match input {
            crate::OverlayInput::All => { let _ = self.connection.shape_mask(SO::SET, SK::INPUT, self.window, 0, 0, x11rb::NONE).ok().and_then(|r| r.check().ok()); }
            crate::OverlayInput::None => self.regions(&[], 1.0),
            _ => {}
        }
    }
    pub fn take_pointer(&self, scale: f32) -> Option<(Option<(f32, f32)>, (i32, i32))> {
        let desktop = self.watch.borrow().as_ref()?.take()?;
        if self.continuous_click_through() {
            return Some((None, desktop));
        }
        let p = self.connection.translate_coordinates(self.window, self.root, 0, 0).ok()?.reply().ok()?;
        Some((Some(((desktop.0 - i32::from(p.dst_x)) as f32 / scale, (desktop.1 - i32::from(p.dst_y)) as f32 / scale)), desktop))
    }
    pub fn regions(&mut self, rects: &[[f32; 4]], scale: f32) {
        let mapped = || rects.iter().filter_map(|r| x11_input_rect(r, scale));
        if self.last.as_ref().is_some_and(|last| {
            mapped().map(|r| (r.x, r.y, r.width, r.height)).eq(last.iter().map(|r| (r.x, r.y, r.width, r.height)))
        }) {
            return;
        }
        self.scratch.clear();
        self.scratch.extend(mapped());
        // X11 retains its implicit button grab through release even if input shape changes.
        if self.connection.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, self.window, 0, 0, &self.scratch)
            .ok().and_then(|request| request.check().ok()).is_some() {
            // This connection is separate from wgpu's. Wait for the shape to be applied
            // before presenting pixels, rather than racing two independent X11 streams.
            std::mem::swap(self.last.get_or_insert_with(Vec::new), &mut self.scratch);
        }
    }
}

pub(crate) fn x11_input_rect(r: &[f32; 4], scale: f32) -> Option<Rectangle> {
    if r.iter().any(|v| v.is_nan()) || !scale.is_finite() || scale <= 0.0 { return None; }
    let x = (r[0] * scale).floor().max(0.0).min(f32::from(i16::MAX)) as i16;
    let y = (r[1] * scale).floor().max(0.0).min(f32::from(i16::MAX)) as i16;
    let width = ((r[2] * scale).ceil() - f32::from(x)).clamp(0.0, f32::from(u16::MAX)) as u16;
    let height = ((r[3] * scale).ceil() - f32::from(y)).clamp(0.0, f32::from(u16::MAX)) as u16;
    (width > 0 && height > 0).then_some(Rectangle { x, y, width, height })
}

impl Drop for InputWindow { fn drop(&mut self) { self.hide(); } }

pub(crate) fn pointer_position() -> Option<(i32, i32)> {
    super::query::with_connection(|q| {
        super::query::classify_reply((|| -> Result<_, x11rb::errors::ReplyError> {
            let p = q.connection.query_pointer(q.root)?.reply()?;
            Ok(p.same_screen.then_some((i32::from(p.root_x), i32::from(p.root_y))))
        })())
    })
}

pub(crate) fn output_crtc(output: u32) -> Option<u32> {
    use x11rb::protocol::randr::ConnectionExt as _;
    super::query::with_connection(|q| {
        super::query::classify_reply((|| -> Result<_, x11rb::errors::ReplyError> {
            let crtc = q.connection.randr_get_output_info(output, x11rb::CURRENT_TIME)?.reply()?.crtc;
            Ok((crtc != 0).then_some(crtc))
        })())
    })
}

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;

