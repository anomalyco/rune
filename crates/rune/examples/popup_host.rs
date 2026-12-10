//! Opt-in demo for `rune::popup::PopupHost` (out-of-window anchored popups on Wayland, macOS, and Windows).
//!
//! Demonstrates binding `PopupHost` to a `WindowHandle`, registering a UI-thread wake callback,
//! opening interactive native popup surfaces (Wayland `xdg_popup`, macOS `NSPanel`, and Win32 `WS_POPUP` GPU
//! surfaces via `open_stateful` / `open_interactive`)
//! with clickable, hoverable, scrollable, and keyboard-navigable rows (`ArrowUp`/`ArrowDown`/
//! `Enter`/`Space`/`Escape`), draining `PopupHost::drain_actions()` + `poll_events()`, scheduling
//! bounded acquire-miss retries via `PopupHost::schedule_retry_wake(tx)`, forwarding parent focus
//! and close transitions, and degrading cleanly to `PopupPlacement::resolve_in_bounds` whenever
//! `PopupHost` returns `PopupOutcome::FallbackInWindow(reason)` or `FallbackRequired`.

use rune::*;

const WINDOW_W: f32 = 500.0;
const WINDOW_H: f32 = 300.0;
const ROOT_ITEMS: [&str; 6] = [
    "Cut",
    "Copy",
    "Paste",
    "Duplicate",
    "Share submenu >",
    "Delete",
];
const SUBMENU_ITEMS: [&str; 3] = ["Copy link", "Export PNG", "Export SVG"];

struct MenuState {
    selected: usize,
    sender: PopupActionSender,
}

fn root_menu_view(s: &MenuState, _: &mut Cx<MenuState>) -> El {
    let mut rows = col().w_full().gap(2.0);
    for (idx, label) in ROOT_ITEMS.iter().enumerate() {
        let active = idx == s.selected;
        let is_submenu = *label == "Share submenu >";
        let handler = if is_submenu {
            s.sender.on_press("open-submenu")
        } else {
            s.sender.on_press_with_dismiss("pick", *label)
        };
        rows = rows.child(
            el().key(format!("root-item-{idx}"))
                .w_full()
                .h(28.0)
                .px(10.0)
                .radius(6.0)
                .fill(if active {
                    oklch(0.38, 0.08, 255.0)
                } else {
                    oklch(0.24, 0.02, 255.0)
                })
                .hover_fill(oklch(0.36, 0.06, 255.0))
                .on_hover_change(move |st: &mut MenuState, over, _| {
                    if over {
                        st.selected = idx;
                    }
                })
                .on_press(handler)
                .child(text(*label)),
        );
    }
    el().key("root-menu")
        .w_full()
        .h_full()
        .padding(8.0)
        .radius(10.0)
        .fill(oklch(0.21, 0.025, 255.0))
        .focusable(true)
        .autofocus()
        .on_key(|st: &mut MenuState, ev, tx| match &ev.key {
            Key::Down => {
                st.selected = (st.selected + 1) % ROOT_ITEMS.len();
                true
            }
            Key::Up => {
                st.selected = (st.selected + ROOT_ITEMS.len() - 1) % ROOT_ITEMS.len();
                true
            }
            Key::Right if ROOT_ITEMS[st.selected] == "Share submenu >" => {
                st.sender.emit("open-submenu");
                true
            }
            Key::Enter => {
                let label = ROOT_ITEMS[st.selected];
                if label == "Share submenu >" {
                    st.sender.emit("open-submenu");
                } else {
                    st.sender.emit_with("pick", label);
                    tx.close_window();
                }
                true
            }
            Key::Text(t) if t == " " => {
                st.sender.emit_with("pick", ROOT_ITEMS[st.selected]);
                tx.close_window();
                true
            }
            _ => false,
        })
        .child(
            el().key("root-scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec::default())
                .child(rows),
        )
}

fn submenu_card(ctx: &PopupContext) -> El {
    let sender = ctx.sender();
    let mut list = col()
        .w_full()
        .h_full()
        .padding(8.0)
        .gap(2.0)
        .radius(10.0)
        .fill(oklch(0.23, 0.03, 255.0));
    for item in SUBMENU_ITEMS {
        list = list.child(
            el().key(item)
                .w_full()
                .h(26.0)
                .px(8.0)
                .radius(6.0)
                .hover_fill(oklch(0.38, 0.07, 255.0))
                .on_press(sender.on_press_with_dismiss("pick-sub", item))
                .child(text(item)),
        );
    }
    list
}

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

impl State {
    fn current_placement(&self) -> PopupPlacement {
        let anchor = PopupAnchorRect::new(24.0, 64.0, 160.0, 32.0);
        if self.flipped {
            PopupPlacement::above(anchor, (200.0, 148.0), 6.0)
                .parent_size(WINDOW_W, WINDOW_H)
                .reactive(true)
        } else {
            PopupPlacement::below(anchor, (200.0, 148.0), 6.0)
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
        match self.host.open_stateful(
            &spec,
            |sender| MenuState {
                selected: 0,
                sender,
            },
            root_menu_view,
        ) {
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

    fn open_nested(&mut self) {
        let Some(root) = self.root else {
            self.status = "Open root native popup first".into();
            return;
        };
        if let Some(child) = self.nested.take() {
            self.host
                .dismiss(child.id(), PopupDismissReason::Programmatic);
        }
        let child_placement = PopupPlacement::right_of(
            PopupAnchorRect::new(0.0, 96.0, 200.0, 28.0),
            (156.0, 102.0),
            4.0,
        );
        let spec = PopupSpec::nested(root.id(), child_placement).grab(PopupGrabPolicy::PreferGrab);
        match self.host.open_interactive(&spec, submenu_card) {
            PopupOutcome::Native(handle) => {
                self.status = format!("Opened submenu {}", handle.id());
                self.nested = Some(handle);
            }
            PopupOutcome::FallbackInWindow(reason) => {
                self.status = format!("Nested fallback: {reason:?}");
            }
        }
    }

    fn toggle_nested(&mut self) {
        if let Some(child) = self.nested.take() {
            self.host
                .dismiss(child.id(), PopupDismissReason::Programmatic);
            self.status = "Closed nested popup".into();
            return;
        }
        self.open_nested();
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

fn poll_state(s: &mut State, _: f64, tx: &mut Tx) -> bool {
    let notes = s.host.poll_events();
    let actions = s.host.drain_actions();
    let _ = s.host.schedule_retry_wake(tx);
    if notes.is_empty() && actions.is_empty() {
        return false;
    }
    let mut changed = false;
    for action in actions {
        match action.id() {
            "open-submenu" => {
                s.open_nested();
                changed = true;
            }
            "pick" => {
                s.status = format!("Picked: {}", action.payload().unwrap_or(""));
                changed = true;
            }
            "pick-sub" => {
                s.status = format!("Picked submenu: {}", action.payload().unwrap_or(""));
                if let Some(root) = s.root.take() {
                    s.nested = None;
                    s.host.dismiss(root.id(), PopupDismissReason::Programmatic);
                }
                changed = true;
            }
            _ => {}
        }
    }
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
                if reason != PopupDismissReason::SurfaceFailed && !s.status.starts_with("Picked") {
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
                    .child(button("Toggle menu", State::toggle_root))
                    .child(button("Submenu", State::toggle_nested))
                    .child(button("Reposition", State::flip_reposition)),
            )
            .child(text(s.status.clone())),
    );
    if let Some(rect) = s.in_window_fallback {
        let mut fallback_col = col()
            .absolute(rect.x(), rect.y())
            .size(rect.width(), rect.height())
            .padding(8.0)
            .gap(2.0)
            .radius(8.0)
            .fill(oklch(0.24, 0.03, 255.0));
        for item in &ROOT_ITEMS[..4] {
            let picked = *item;
            fallback_col = fallback_col.child(
                el().key(picked)
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .radius(6.0)
                    .hover_fill(oklch(0.36, 0.06, 255.0))
                    .on_press(move |st: &mut State| {
                        st.status = format!("Picked (fallback): {picked}");
                        st.in_window_fallback = None;
                    })
                    .child(text(picked)),
            );
        }
        root = root.child(fallback_col);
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
