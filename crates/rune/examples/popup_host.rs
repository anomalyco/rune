//! Opt-in demo for `rune::popup::PopupHost` (out-of-window anchored popups, #1369 Phase 1b).
//!
//! Demonstrates binding `PopupHost` to a `WindowHandle`, registering a UI-thread wake callback,
//! opening native Wayland `xdg_popup` surfaces with retained `El` subtrees via `open_with`,
//! draining `PopupHost::poll_events()` from `AppSpec::poll`, forwarding parent focus and close
//! transitions, and degrading cleanly to `PopupPlacement::resolve_in_bounds` whenever
//! `PopupHost::open_with` returns `PopupOutcome::FallbackInWindow(reason)` (or when
//! `PopupNotification::FallbackRequired` arrives after a runtime surface failure).

use rune::*;

const WINDOW_W: f32 = 460.0;
const WINDOW_H: f32 = 280.0;

struct State {
    host: PopupHost,
    root: Option<PopupHandle>,
    nested: Option<PopupHandle>,
    in_window_fallback: Option<PopupAnchorRect>,
    flipped: bool,
    status: String,
    focus_restores: u32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            host: PopupHost::new(),
            root: None,
            nested: None,
            in_window_fallback: None,
            flipped: false,
            status: "Closed".into(),
            focus_restores: 0,
        }
    }
}

fn popup_card(title: &'static str, rect: PopupAnchorRect, scale: f32) -> El {
    col()
        .w_full()
        .h_full()
        .padding(12.0)
        .gap(6.0)
        .radius(10.0)
        .fill(oklch(0.24, 0.03, 255.0))
        .child(text(title))
        .child(text(format!(
            "{:.0}x{:.0} @{scale:.2}x",
            rect.width(),
            rect.height()
        )))
}

impl State {
    fn current_placement(&self) -> PopupPlacement {
        let anchor = PopupAnchorRect::new(24.0, 64.0, 160.0, 32.0);
        if self.flipped {
            PopupPlacement::above(anchor, (200.0, 110.0), 6.0)
                .parent_size(WINDOW_W, WINDOW_H)
                .reactive(true)
        } else {
            PopupPlacement::below(anchor, (200.0, 110.0), 6.0)
                .parent_size(WINDOW_W, WINDOW_H)
                .reactive(true)
        }
    }

    fn show_fallback(
        &mut self,
        placement: PopupPlacement,
        label: &str,
        reason: PopupFallbackReason,
    ) {
        let bounds = PopupAnchorRect::new(0.0, 0.0, WINDOW_W, WINDOW_H);
        let resolved = placement.resolve_in_bounds(bounds, self.host.scale_factor());
        self.in_window_fallback = Some(resolved.rect());
        self.status = format!("{label}: {reason:?}");
    }

    fn toggle_root(&mut self) {
        if let Some(handle) = self.root.take() {
            self.nested = None;
            self.host
                .dismiss(handle.id(), PopupDismissReason::Programmatic);
            self.status = "Dismissed".into();
            return;
        }
        if self.in_window_fallback.take().is_some() {
            self.status = "Closed in-window fallback".into();
            return;
        }
        let placement = self.current_placement();
        let spec = PopupSpec::new(placement).grab(PopupGrabPolicy::PreferGrab);
        match self.host.open_with(&spec, |rect, scale| {
            popup_card("Native xdg_popup", rect, scale)
        }) {
            PopupOutcome::Native(handle) => {
                self.status = format!(
                    "Native popup {} (grab={})",
                    handle.id(),
                    handle.grab_attached()
                );
                self.root = Some(handle);
            }
            PopupOutcome::FallbackInWindow(reason) => {
                self.show_fallback(placement, "FallbackInWindow", reason);
            }
        }
    }

    fn toggle_nested(&mut self) {
        let Some(root) = self.root else {
            self.status = "Open root native popup first".into();
            return;
        };
        if let Some(child) = self.nested.take() {
            self.host
                .dismiss(child.id(), PopupDismissReason::Programmatic);
            self.status = "Closed nested popup".into();
            return;
        }
        let child_placement = PopupPlacement::right_of(
            PopupAnchorRect::new(0.0, 28.0, 200.0, 28.0),
            (150.0, 84.0),
            4.0,
        );
        let spec = PopupSpec::nested(root.id(), child_placement).grab(PopupGrabPolicy::PreferGrab);
        match self.host.open_with(&spec, |rect, scale| {
            popup_card("Nested submenu", rect, scale)
        }) {
            PopupOutcome::Native(handle) => {
                self.status = format!("Opened nested {}", handle.id());
                self.nested = Some(handle);
            }
            PopupOutcome::FallbackInWindow(reason) => {
                self.status = format!("Nested fallback: {reason:?}");
            }
        }
    }

    fn flip_reposition(&mut self) {
        self.flipped = !self.flipped;
        let placement = self.current_placement();
        if let Some(root) = self.root {
            match self.host.reposition(root.id(), placement) {
                Ok(token) => self.status = format!("Reposition requested (token {token})"),
                Err(reason) => self.status = format!("Reposition skipped: {reason:?}"),
            }
        } else if self.in_window_fallback.is_some() {
            let bounds = PopupAnchorRect::new(0.0, 0.0, WINDOW_W, WINDOW_H);
            let resolved = placement.resolve_in_bounds(bounds, self.host.scale_factor());
            self.in_window_fallback = Some(resolved.rect());
            self.status = format!("Fallback repositioned (flipped_y={})", resolved.flipped_y());
        }
    }
}

fn poll_state(s: &mut State, _: f64, _: &mut Tx) -> bool {
    let notes = s.host.poll_events();
    if notes.is_empty() {
        return false;
    }
    let mut changed = false;
    for note in notes {
        match note {
            PopupNotification::Placed {
                id,
                rect,
                scale_factor,
                ..
            } => {
                s.status = format!(
                    "Placed {id} at ({:.0}, {:.0}) {:.0}x{:.0} @{scale_factor:.2}x",
                    rect.x(),
                    rect.y(),
                    rect.width(),
                    rect.height(),
                );
                changed = true;
            }
            PopupNotification::Repositioned {
                id, token, rect, ..
            } => {
                s.status = format!(
                    "Repositioned {id} (token {token}) -> ({:.0}, {:.0})",
                    rect.x(),
                    rect.y(),
                );
                changed = true;
            }
            PopupNotification::RepositionUnsupported { id } => {
                s.status = format!("Reposition unsupported for {id}");
                changed = true;
            }
            PopupNotification::FallbackRequired { id, reason } => {
                if s.root.is_some_and(|h| h.id() == id) {
                    let placement = s.current_placement();
                    s.show_fallback(placement, "Surface fallback", reason);
                } else {
                    s.status = format!("Surface fallback for {id}: {reason:?}");
                }
                changed = true;
            }
            PopupNotification::Dismissed { id, reason } => {
                if s.nested.is_some_and(|h| h.id() == id) {
                    s.nested = None;
                }
                if s.root.is_some_and(|h| h.id() == id) {
                    s.root = None;
                    s.nested = None;
                }
                if reason != PopupDismissReason::SurfaceFailed {
                    s.status = format!("Dismissed {id}: {reason:?}");
                }
                changed = true;
            }
            PopupNotification::RestoreParentFocus => {
                let _ = s.host.take_parent_focus_restore();
                s.focus_restores = s.focus_restores.saturating_add(1);
                changed = true;
            }
            PopupNotification::SerialInvalidated { serial } => {
                s.status = format!("Grab serial {} invalidated", serial.serial());
                changed = true;
            }
            _ => {}
        }
    }
    changed
}

fn button(label: &'static str, on_click: impl Fn(&mut State) + 'static) -> El {
    el().padding(8.0)
        .radius(6.0)
        .fill(oklch(0.42, 0.03, 255.0))
        .child(text(label))
        .on_press(on_click)
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut root = el().size(WINDOW_W, WINDOW_H).child(
        col()
            .padding(24.0)
            .gap(12.0)
            .child(text(format!(
                "PopupHost native ready: {}  ·  focus restores: {}",
                s.host.is_native_supported(),
                s.focus_restores,
            )))
            .child(
                row()
                    .gap(8.0)
                    .child(button("Toggle popup", State::toggle_root))
                    .child(button("Nested", State::toggle_nested))
                    .child(button("Reposition", State::flip_reposition)),
            )
            .child(text(s.status.clone())),
    );
    if let Some(rect) = s.in_window_fallback {
        root = root.child(
            el().absolute(rect.x(), rect.y())
                .size(rect.width(), rect.height())
                .padding(10.0)
                .radius(8.0)
                .fill(oklch(0.28, 0.03, 255.0))
                .child(text("In-window fallback popup")),
        );
    }
    root
}

fn main() {
    let spec = AppSpec {
        poll: Some(poll_state),
        ..AppSpec::new(
            "Rune PopupHost demo",
            (WINDOW_W, WINDOW_H),
            State::default,
            view,
        )
    };
    let app = App::new(spec);
    let handle = app.handle();
    app.on_window(move |window| {
        let win = window.clone();
        let wake_handle = handle.clone();
        handle.update(move |s: &mut State, _| {
            s.host.bind_window(win);
            s.host.set_waker(move || wake_handle.wake());
        });
    })
    .on_focus(|s, focused, _| s.host.handle_parent_focus_changed(focused))
    .on_close(|s, _| s.host.handle_parent_closed())
    .run();
}
