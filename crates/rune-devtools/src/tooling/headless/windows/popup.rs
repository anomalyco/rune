//! Pointer and wheel routing from headless `--script` runs into open simulated `PopupHost`
//! surfaces: topmost non-passive hit-testing, leave notifications, button-down capture until
//! release or popup close, and outside-press dismissal.

use crate::tooling::Kind;

use super::WindowPool;

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct PopupPointerState;

#[cfg(target_arch = "wasm32")]
impl PopupPointerState {
    #[inline]
    pub(super) const fn pointer_at(&self) -> Option<(f32, f32)> {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use rune_host::app::headless_run::{
        HeadlessPopupHit, HeadlessPopupInput, HeadlessPopupKey,
        broadcast_headless_popup_outside_press, has_headless_popup_surfaces,
        headless_popup_surface_origin, hit_headless_popup, push_headless_popup_input,
    };
    use rune_host::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};

    use crate::machine::Effects;
    use crate::tooling::Kind;
    use crate::tooling::events::PointerStep;
    use crate::{GesturePhase, Mods, PointerButton};

    /// Explicit pointer hover/capture state across the active window and open simulated popups.
    #[derive(Clone, Debug, Default, PartialEq)]
    #[doc(hidden)] pub enum PopupPointerState {
        /// Pointer is not hovering or captured by any simulated popup.
        #[default]
        Window,
        /// Pointer is hovering a mapped, non-passive simulated popup with no button held.
        /// `at` stores the last position in parent-window view points for positionless wheel steps.
        Hovering {
            target: HeadlessPopupKey,
            at: (f32, f32),
        },
        /// One or more buttons went down on `target`; pointer and wheel events stay with `target`
        /// until every held button is released or `target` closes.
        Captured {
            target: HeadlessPopupKey,
            at: (f32, f32),
            buttons: Vec<PointerButton>,
        },
    }

    impl PopupPointerState {
        #[inline]
        pub(in super::super) fn pointer_at(&self) -> Option<(f32, f32)> {
            match self {
                Self::Window => None,
                Self::Hovering { target, at } | Self::Captured { target, at, .. } => {
                    headless_popup_surface_origin(*target).map(|_| *at)
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum RoutedKind {
        Move,
        Down(PointerButton),
        Up(PointerButton),
        Wheel(WheelInput),
        Fling,
        Leave,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct PopupPointerEvent {
        kind: RoutedKind,
        /// Parent-window view points (saved for positionless wheel events).
        view_at: (f32, f32),
        /// Parent-window logical points (before dividing by window zoom).
        win_at: (f32, f32),
        /// Backing-surface origin of the currently captured popup when it is still open.
        captured_origin: Option<(f32, f32)>,
        /// Topmost mapped non-passive popup under `win_at`, if any.
        hit: Option<HeadlessPopupHit>,
        /// True when the parent window itself currently holds pointer capture (e.g. a drag that
        /// began on the window).
        window_captured: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum PopupPointerEffect {
        LeaveWindow,
        Send {
            host_id: u64,
            input: HeadlessPopupInput,
        },
        OutsidePress {
            except_host: Option<u64>,
        },
        ForwardToWindow,
    }

    #[inline]
    fn local_point((wx, wy): (f32, f32), (ox, oy): (f32, f32)) -> (f32, f32) {
        (wx - ox, wy - oy)
    }

    fn push_leave_if_other(
        effects: &mut Effects<PopupPointerEffect>,
        prev: Option<HeadlessPopupKey>,
        next: Option<HeadlessPopupKey>,
    ) {
        if let Some(prev) = prev
            && Some(prev) != next
        {
            effects.push(PopupPointerEffect::Send {
                host_id: prev.host_id,
                input: HeadlessPopupInput::PointerLeave {
                    popup_id: prev.popup_id,
                },
            });
        }
    }

    fn step_popup_pointer(
        state: &mut PopupPointerState,
        ev: PopupPointerEvent,
    ) -> Effects<PopupPointerEffect> {
        // Drop stale capture if the popup closed while a button was held.
        if matches!(state, PopupPointerState::Captured { .. }) && ev.captured_origin.is_none() {
            *state = PopupPointerState::Window;
        }

        let mut effects = Effects::none();

        if let PopupPointerState::Captured { target, at, buttons } = state {
            let target = *target;
            let origin = ev.captured_origin.unwrap_or((0.0, 0.0));
            let (lx, ly) = local_point(ev.win_at, origin);
            match ev.kind {
                RoutedKind::Move => {
                    *at = ev.view_at;
                    effects.push(PopupPointerEffect::Send {
                        host_id: target.host_id,
                        input: HeadlessPopupInput::PointerMove {
                            popup_id: target.popup_id,
                            x: lx,
                            y: ly,
                        },
                    });
                }
                RoutedKind::Down(button) => {
                    *at = ev.view_at;
                    if !buttons.contains(&button) {
                        buttons.push(button);
                    }
                    effects.push(PopupPointerEffect::Send {
                        host_id: target.host_id,
                        input: HeadlessPopupInput::PointerButton {
                            popup_id: target.popup_id,
                            x: lx,
                            y: ly,
                            button,
                            pressed: true,
                        },
                    });
                }
                RoutedKind::Up(button) => {
                    *at = ev.view_at;
                    buttons.retain(|&b| b != button);
                    effects.push(PopupPointerEffect::Send {
                        host_id: target.host_id,
                        input: HeadlessPopupInput::PointerButton {
                            popup_id: target.popup_id,
                            x: lx,
                            y: ly,
                            button,
                            pressed: false,
                        },
                    });
                    if buttons.is_empty() {
                        match ev.hit {
                            Some(hit) if hit.key == target => {
                                *state = PopupPointerState::Hovering {
                                    target,
                                    at: ev.view_at,
                                };
                            }
                            Some(hit) => {
                                effects.push(PopupPointerEffect::Send {
                                    host_id: target.host_id,
                                    input: HeadlessPopupInput::PointerLeave {
                                        popup_id: target.popup_id,
                                    },
                                });
                                let (nx, ny) = local_point(ev.win_at, hit.surface_origin);
                                effects.push(PopupPointerEffect::Send {
                                    host_id: hit.key.host_id,
                                    input: HeadlessPopupInput::PointerMove {
                                        popup_id: hit.key.popup_id,
                                        x: nx,
                                        y: ny,
                                    },
                                });
                                *state = PopupPointerState::Hovering {
                                    target: hit.key,
                                    at: ev.view_at,
                                };
                            }
                            None => {
                                effects.push(PopupPointerEffect::Send {
                                    host_id: target.host_id,
                                    input: HeadlessPopupInput::PointerLeave {
                                        popup_id: target.popup_id,
                                    },
                                });
                                *state = PopupPointerState::Window;
                            }
                        }
                    }
                }
                RoutedKind::Wheel(wheel) => {
                    *at = ev.view_at;
                    effects.push(PopupPointerEffect::Send {
                        host_id: target.host_id,
                        input: HeadlessPopupInput::PointerWheel {
                            popup_id: target.popup_id,
                            x: lx,
                            y: ly,
                            wheel,
                        },
                    });
                }
                RoutedKind::Fling => {}
                RoutedKind::Leave => {
                    effects.push(PopupPointerEffect::ForwardToWindow);
                }
            }
            return effects;
        }

        let prev_hover = match *state {
            PopupPointerState::Hovering { target, .. } => Some(target),
            PopupPointerState::Window | PopupPointerState::Captured { .. } => None,
        };

        if ev.kind == RoutedKind::Leave {
            push_leave_if_other(&mut effects, prev_hover, None);
            *state = PopupPointerState::Window;
            effects.push(PopupPointerEffect::ForwardToWindow);
            return effects;
        }

        // Keep an active drag that started on the window attached to the window.
        if ev.window_captured && matches!(ev.kind, RoutedKind::Move | RoutedKind::Up(_)) {
            push_leave_if_other(&mut effects, prev_hover, None);
            *state = PopupPointerState::Window;
            effects.push(PopupPointerEffect::ForwardToWindow);
            return effects;
        }

        let Some(hit) = ev.hit else {
            push_leave_if_other(&mut effects, prev_hover, None);
            *state = PopupPointerState::Window;
            if matches!(ev.kind, RoutedKind::Down(_)) {
                effects.push(PopupPointerEffect::OutsidePress { except_host: None });
            }
            effects.push(PopupPointerEffect::ForwardToWindow);
            return effects;
        };

        push_leave_if_other(&mut effects, prev_hover, Some(hit.key));
        if prev_hover.is_none() {
            effects.push(PopupPointerEffect::LeaveWindow);
        }
        let (lx, ly) = local_point(ev.win_at, hit.surface_origin);
        match ev.kind {
            RoutedKind::Move => {
                *state = PopupPointerState::Hovering {
                    target: hit.key,
                    at: ev.view_at,
                };
                effects.push(PopupPointerEffect::Send {
                    host_id: hit.key.host_id,
                    input: HeadlessPopupInput::PointerMove {
                        popup_id: hit.key.popup_id,
                        x: lx,
                        y: ly,
                    },
                });
            }
            RoutedKind::Down(button) => {
                *state = PopupPointerState::Captured {
                    target: hit.key,
                    at: ev.view_at,
                    buttons: vec![button],
                };
                effects.push(PopupPointerEffect::OutsidePress {
                    except_host: Some(hit.key.host_id),
                });
                effects.push(PopupPointerEffect::Send {
                    host_id: hit.key.host_id,
                    input: HeadlessPopupInput::PointerButton {
                        popup_id: hit.key.popup_id,
                        x: lx,
                        y: ly,
                        button,
                        pressed: true,
                    },
                });
            }
            RoutedKind::Up(button) => {
                *state = PopupPointerState::Hovering {
                    target: hit.key,
                    at: ev.view_at,
                };
                effects.push(PopupPointerEffect::Send {
                    host_id: hit.key.host_id,
                    input: HeadlessPopupInput::PointerButton {
                        popup_id: hit.key.popup_id,
                        x: lx,
                        y: ly,
                        button,
                        pressed: false,
                    },
                });
            }
            RoutedKind::Wheel(wheel) => {
                *state = PopupPointerState::Hovering {
                    target: hit.key,
                    at: ev.view_at,
                };
                effects.push(PopupPointerEffect::Send {
                    host_id: hit.key.host_id,
                    input: HeadlessPopupInput::PointerWheel {
                        popup_id: hit.key.popup_id,
                        x: lx,
                        y: ly,
                        wheel,
                    },
                });
            }
            RoutedKind::Fling => {
                *state = PopupPointerState::Hovering {
                    target: hit.key,
                    at: ev.view_at,
                };
            }
            RoutedKind::Leave => {}
        }
        effects
    }

    fn classify_step(step: PointerStep) -> RoutedKind {
        match step {
            PointerStep::Move => RoutedKind::Move,
            PointerStep::Down => RoutedKind::Down(PointerButton::Primary),
            PointerStep::Up => RoutedKind::Up(PointerButton::Primary),
            PointerStep::SecondaryDown => RoutedKind::Down(PointerButton::Secondary),
            PointerStep::SecondaryUp => RoutedKind::Up(PointerButton::Secondary),
            PointerStep::ButtonDown(b) => RoutedKind::Down(b),
            PointerStep::ButtonUp(b) => RoutedKind::Up(b),
        }
    }

    fn classify_kind(kind: &Kind) -> Option<RoutedKind> {
        Some(match kind {
            Kind::Move => RoutedKind::Move,
            Kind::Down => RoutedKind::Down(PointerButton::Primary),
            Kind::Up => RoutedKind::Up(PointerButton::Primary),
            Kind::SecondaryDown => RoutedKind::Down(PointerButton::Secondary),
            Kind::SecondaryUp => RoutedKind::Up(PointerButton::Secondary),
            Kind::ButtonDown(b) => RoutedKind::Down(*b),
            Kind::ButtonUp(b) => RoutedKind::Up(*b),
            Kind::PointerWith { step, .. } => classify_step(*step),
            Kind::PointerLeave => RoutedKind::Leave,
            Kind::Wheel(dx, dy) => RoutedKind::Wheel(WheelInput {
                dx: *dx,
                dy: *dy,
                ticks: CompactOptF32::NONE,
                ticks_x: CompactOptF32::NONE,
                unrouted_dy: None,
                page: false,
                mods: Mods::default(),
                phase: GesturePhase::Moved,
                cancelled: false,
                precise: true,
                notch: false,
                pinch: false,
                source: WheelSourceKind::Unknown,
            }),
            Kind::WheelEvent(ev) => RoutedKind::Wheel(WheelInput {
                dx: ev.dx,
                dy: ev.dy,
                ticks: CompactOptF32::from_option(ev.ticks),
                ticks_x: CompactOptF32::from_option(ev.ticks_x),
                unrouted_dy: ev.unrouted_dy,
                page: ev.page,
                mods: ev.mods,
                phase: ev.phase,
                cancelled: ev.cancelled,
                precise: ev.precise,
                notch: ev.notch,
                pinch: false,
                source: WheelSourceKind::Unknown,
            }),
            Kind::Fling(..) => RoutedKind::Fling,
            _ => return None,
        })
    }

    pub(super) fn dispatch(
        pool: &mut super::WindowPool,
        target_idx: usize,
        kind: &Kind,
        at: (f32, f32),
        t: f64,
    ) {
        if matches!(pool.popup_pointer, PopupPointerState::Window) && !has_headless_popup_surfaces()
        {
            pool.windows[target_idx].app.script_input_at(kind, at, t);
            return;
        }
        let Some(routed) = classify_kind(kind) else {
            pool.windows[target_idx].app.script_input_at(kind, at, t);
            return;
        };
        let (zoom, window_captured) = {
            let rt = pool.windows[target_idx].app.rt();
            (rt.zoom(), rt.pointer_captured())
        };
        let win_at = (at.0 * zoom, at.1 * zoom);
        let captured_origin = match &pool.popup_pointer {
            PopupPointerState::Captured { target, .. } => headless_popup_surface_origin(*target),
            PopupPointerState::Window | PopupPointerState::Hovering { .. } => None,
        };
        let hit = if routed == RoutedKind::Leave {
            None
        } else {
            hit_headless_popup(win_at.0, win_at.1)
        };
        let effects = step_popup_pointer(
            &mut pool.popup_pointer,
            PopupPointerEvent {
                kind: routed,
                view_at: at,
                win_at,
                captured_origin,
                hit,
                window_captured,
            },
        );
        for effect in effects {
            match effect {
                PopupPointerEffect::LeaveWindow => {
                    let rt = pool.windows[target_idx].app.rt_mut();
                    if rt.pointer().is_some() {
                        rt.pointer_leave();
                    }
                }
                PopupPointerEffect::Send { host_id, input } => {
                    push_headless_popup_input(host_id, input);
                }
                PopupPointerEffect::OutsidePress { except_host } => {
                    broadcast_headless_popup_outside_press(except_host);
                }
                PopupPointerEffect::ForwardToWindow => {
                    pool.windows[target_idx].app.script_input_at(kind, at, t);
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use imp::PopupPointerState;

impl WindowPool {
    /// Dispatches a script input event to the topmost mapped non-passive simulated popup at `at`
    /// (respecting popup hover leave, button-down capture, and outside-press dismissal), or falls
    /// through to `self.windows[target_idx]`.
    #[doc(hidden)] pub fn dispatch_script_input(
        &mut self,
        target_idx: usize,
        kind: &Kind,
        at: (f32, f32),
        t: f64,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        imp::dispatch(self, target_idx, kind, at, t);
        #[cfg(target_arch = "wasm32")]
        self.windows[target_idx].app.script_input_at(kind, at, t);
    }
}
