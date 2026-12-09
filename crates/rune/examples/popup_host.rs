//! Opt-in demo for `rune::popup::PopupHost` (out-of-window anchored popups, #1369 Phase 1).
//!
//! On Wayland, binds `PopupHost` to the app's `WindowHandle` and opens an `xdg_popup` (plus an
//! optional nested child `xdg_popup`) anchored below the trigger button. On macOS, Windows, X11,
//! and other targets without a Phase 1 native backend, `PopupHost::open` returns an explicit
//! `PopupOutcome::FallbackInWindow(reason)` and the view renders the popup clipped inside the
//! window using `PopupPlacement::resolve_in_bounds`.

use rune::*;

const WINDOW_W: f32 = 420.0;
const WINDOW_H: f32 = 260.0;

struct State {
    host: PopupHost,
    root: Option<PopupHandle>,
    nested: Option<PopupHandle>,
    in_window_fallback: Option<PopupAnchorRect>,
    flipped: bool,
    status: String,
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
        }
    }
}

impl State {
    fn current_placement(&self) -> PopupPlacement {
        let anchor = PopupAnchorRect::new(24.0, 56.0, 160.0, 32.0);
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

    fn toggle_root(&mut self) {
        if let Some(handle) = self.root.take() {
            self.nested = None;
            self.host.dismiss(handle.id(), PopupDismissReason::Programmatic);
            self.status = "Dismissed".into();
            return;
        }
        if self.in_window_fallback.take().is_some() {
            self.status = "Closed in-window fallback".into();
            return;
        }
        let placement = self.current_placement();
        let spec = PopupSpec::new(placement).grab(PopupGrabPolicy::PreferGrab);
        match self.host.open(&spec) {
            PopupOutcome::Native(handle) => {
                self.status = format!("Native popup {} (grab={})", handle.id(), handle.grab_attached());
                self.root = Some(handle);
            }
            PopupOutcome::FallbackInWindow(reason) => {
                let bounds = PopupAnchorRect::new(0.0, 0.0, WINDOW_W, WINDOW_H);
                let resolved = placement.resolve_in_bounds(bounds, self.host.scale_factor());
                self.in_window_fallback = Some(resolved.rect());
                self.status = format!("FallbackInWindow: {reason:?}");
            }
        }
    }

    fn toggle_nested(&mut self) {
        let Some(root) = self.root else {
            self.status = "Open root native popup first".into();
            return;
        };
        if let Some(child) = self.nested.take() {
            self.host.dismiss(child.id(), PopupDismissReason::Programmatic);
            self.status = "Closed nested popup".into();
            return;
        }
        let child_placement = PopupPlacement::right_of(
            PopupAnchorRect::new(0.0, 28.0, 200.0, 28.0),
            (150.0, 84.0),
            4.0,
        );
        let spec = PopupSpec::nested(root.id(), child_placement).grab(PopupGrabPolicy::PreferGrab);
        match self.host.open(&spec) {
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
                "PopupHost native supported: {}",
                s.host.is_native_supported()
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
    let app = App::new(AppSpec::new(
        "Rune PopupHost demo",
        (WINDOW_W, WINDOW_H),
        State::default,
        view,
    ));
    let handle = app.handle();
    app.on_window(move |window| {
        let win = window.clone();
        handle.update(move |s: &mut State, _| s.host.bind_window(win));
    })
    .run();
}