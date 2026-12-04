//! Pure state machines and hole-region math for a Wayland layer-shell outside-press catcher.
//!
//! Keeps hole rounding/subtraction, catcher surface lifecycle, and pointer/touch gesture
//! filtering cross-platform so every invariant runs headless on every target.

use crate::machine::Effects;
use crate::PointerButton;

/// Grows a display-local hole `[x, y, width, height]` (logical points) outward to whole points
/// and clips it to `[0, 0, bounds.0, bounds.1]`. Returns `None` for non-finite, non-positive,
/// or out-of-bounds holes.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn grow_hole(hole: [f32; 4], bounds: (u32, u32)) -> Option<[i32; 4]> {
    let [x, y, w, h] = hole;
    if bounds.0 == 0 || bounds.1 == 0 {
        return None;
    }
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let max_w = i64::from(bounds.0.min(i32::MAX as u32));
    let max_h = i64::from(bounds.1.min(i32::MAX as u32));
    let x0 = (f64::from(x).floor()).clamp(0.0, max_w as f64) as i64;
    let y0 = (f64::from(y).floor()).clamp(0.0, max_h as f64) as i64;
    let x1 = (f64::from(x) + f64::from(w)).ceil().clamp(0.0, max_w as f64) as i64;
    let y1 = (f64::from(y) + f64::from(h)).ceil().clamp(0.0, max_h as f64) as i64;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32])
}

/// Normalizes every caller-supplied `[x, y, width, height]` hole against `bounds`, growing
/// each outward to whole points and discarding empty or invalid rectangles.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn normalize_holes(bounds: (u32, u32), holes: &[[f32; 4]]) -> Vec<[i32; 4]> {
    holes.iter().filter_map(|&hole| grow_hole(hole, bounds)).collect()
}

/// Computes disjoint positive-area `[x, y, width, height]` rectangles in logical points covering
/// `[0, 0, bounds.0, bounds.1]` minus every normalized hole in `holes`.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn subtract_holes(bounds: (u32, u32), holes: &[[f32; 4]]) -> Vec<[i32; 4]> {
    if bounds.0 == 0 || bounds.1 == 0 {
        return Vec::new();
    }
    let max_w = bounds.0.min(i32::MAX as u32) as i32;
    let max_h = bounds.1.min(i32::MAX as u32) as i32;
    let mut pieces: Vec<[i32; 4]> = vec![[0, 0, max_w, max_h]]; // [x0, y0, x1, y1]
    for hole in normalize_holes(bounds, holes) {
        let hx0 = hole[0];
        let hy0 = hole[1];
        let hx1 = hole[0].saturating_add(hole[2]);
        let hy1 = hole[1].saturating_add(hole[3]);
        let mut next = Vec::with_capacity(pieces.len());
        for [rx0, ry0, rx1, ry1] in pieces {
            if hx1 <= rx0 || hx0 >= rx1 || hy1 <= ry0 || hy0 >= ry1 {
                next.push([rx0, ry0, rx1, ry1]);
                continue;
            }
            // Top strip above the hole.
            if hy0 > ry0 {
                next.push([rx0, ry0, rx1, hy0]);
            }
            // Bottom strip below the hole.
            if hy1 < ry1 {
                next.push([rx0, hy1, rx1, ry1]);
            }
            let my0 = ry0.max(hy0);
            let my1 = ry1.min(hy1);
            // Left strip beside the hole.
            if hx0 > rx0 && my1 > my0 {
                next.push([rx0, my0, hx0, my1]);
            }
            // Right strip beside the hole.
            if hx1 < rx1 && my1 > my0 {
                next.push([hx1, my0, rx1, my1]);
            }
        }
        pieces = next;
        if pieces.is_empty() {
            break;
        }
    }
    coalesce_pieces(&mut pieces);
    pieces
        .into_iter()
        .map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0, y1 - y0])
        .collect()
}

/// Merges adjacent `[x0, y0, x1, y1]` rectangles sharing an exact edge to keep `wl_region` compact.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
fn coalesce_pieces(pieces: &mut Vec<[i32; 4]>) {
    loop {
        let mut merged = false;
        'outer: for i in 0..pieces.len() {
            for j in (i + 1)..pieces.len() {
                let a = pieces[i];
                let b = pieces[j];
                // Same horizontal span, touching vertically.
                if a[0] == b[0] && a[2] == b[2] && (a[3] == b[1] || b[3] == a[1]) {
                    pieces[i] = [a[0], a[1].min(b[1]), a[2], a[3].max(b[3])];
                    pieces.swap_remove(j);
                    merged = true;
                    break 'outer;
                }
                // Same vertical span, touching horizontally.
                if a[1] == b[1] && a[3] == b[3] && (a[2] == b[0] || b[2] == a[0]) {
                    pieces[i] = [a[0].min(b[0]), a[1], a[2].max(b[2]), a[3]];
                    pieces.swap_remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            break;
        }
    }
    pieces.sort_unstable();
}

/// True when `(x, y)` lies inside `[0, bounds.0) x [0, bounds.1)` and outside every grown hole
/// `[hx, hy, hw, hh]`. Used to reject drags that end over a hole or over the overlay while the
/// compositor still holds an implicit pointer/touch grab on the catcher surface.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn point_outside_holes(bounds: (u32, u32), grown_holes: &[[i32; 4]], x: f32, y: f32) -> bool {
    if !x.is_finite() || !y.is_finite() || bounds.0 == 0 || bounds.1 == 0 {
        return false;
    }
    let bx = bounds.0 as f64;
    let by = bounds.1 as f64;
    let px = f64::from(x);
    let py = f64::from(y);
    if px < 0.0 || py < 0.0 || px >= bx || py >= by {
        return false;
    }
    !grown_holes.iter().any(|&[hx, hy, hw, hh]| {
        let x0 = f64::from(hx);
        let y0 = f64::from(hy);
        let x1 = x0 + f64::from(hw);
        let y1 = y0 + f64::from(hh);
        px >= x0 && py >= y0 && px < x1 && py < y1
    })
}

/// Lifecycle state of a layer surface's companion outside-press catcher surface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum LifecycleState {
    /// No catcher surface currently exists.
    #[default]
    Inactive,
    /// Catcher `wl_surface` / `zwlr_layer_surface_v1` / `wp_viewport` created on `output` and
    /// committed bufferless; awaiting its first non-zero `configure`.
    Configuring { output: u32 },
    /// Catcher is mapped on `output` with logical size `size` and its last committed input region
    /// `committed_rects`.
    Mapped {
        output: u32,
        size: (u32, u32),
        committed_rects: Vec<[i32; 4]>,
    },
    /// Owning overlay surface is closing, closed, lost its output, failed, or dropping.
    Ended,
}

#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl LifecycleState {
    /// True while a catcher surface exists (`Configuring` or `Mapped`).
    pub(crate) fn has_surface(&self) -> bool {
        matches!(self, Self::Configuring { .. } | Self::Mapped { .. })
    }

    /// Logical size of the mapped catcher surface, if mapped.
    pub(crate) fn mapped_size(&self) -> Option<(u32, u32)> {
        match *self {
            Self::Mapped { size, .. } => Some(size),
            _ => None,
        }
    }

    /// True once the owning overlay has ended and no catcher may be created.
    #[cfg(test)]
    pub(crate) fn is_ended(&self) -> bool {
        matches!(self, Self::Ended)
    }
}

/// Input to the catcher surface lifecycle state machine.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum LifecycleEvent<'a> {
    /// Reconcile desired state against current overlay readiness, output, holes, and protocol support.
    Sync {
        overlay_ready: bool,
        output: Option<u32>,
        holes: Option<&'a [[f32; 4]]>,
        protocols_available: bool,
    },
    /// The catcher's own `zwlr_layer_surface_v1.configure` arrived (already acked on the wire).
    Configure {
        width: u32,
        height: u32,
        holes: &'a [[f32; 4]],
    },
    /// The compositor sent `zwlr_layer_surface_v1.closed` for the catcher itself, or buffer
    /// creation failed.
    CatcherClosed,
    /// Owning overlay surface is closing, closed, lost its output, failed, or dropping.
    End,
}

/// Protocol work requested by a catcher lifecycle transition.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum LifecycleEffect {
    /// Create catcher surface, layer role on `output`, empty input region, viewport, and send the
    /// initial bufferless commit.
    Create { output: u32 },
    /// Attach the 1x1 transparent buffer, set viewport destination `(width, height)`, apply
    /// `input_rects`, and commit.
    Map { width: u32, height: u32, input_rects: Vec<[i32; 4]> },
    /// Update viewport destination `(width, height)`, apply `input_rects`, and commit.
    Resize { width: u32, height: u32, input_rects: Vec<[i32; 4]> },
    /// Apply updated `input_rects` and commit the catcher surface alone.
    UpdateRegion { input_rects: Vec<[i32; 4]> },
    /// Destroy catcher objects strictly in order: viewport, layer role, surface, buffer.
    Destroy,
}

/// Advances `state` on `event` and returns the ordered protocol effects to perform.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn step_lifecycle(state: &mut LifecycleState, event: LifecycleEvent<'_>) -> Effects<LifecycleEffect> {
    match event {
        LifecycleEvent::End => {
            let had = state.has_surface();
            *state = LifecycleState::Ended;
            if had {
                Effects::one(LifecycleEffect::Destroy)
            } else {
                Effects::none()
            }
        }
        LifecycleEvent::CatcherClosed => match state {
            LifecycleState::Configuring { .. } | LifecycleState::Mapped { .. } => {
                *state = LifecycleState::Inactive;
                Effects::one(LifecycleEffect::Destroy)
            }
            LifecycleState::Inactive | LifecycleState::Ended => Effects::none(),
        },
        LifecycleEvent::Configure { width, height, holes } => {
            if width == 0 || height == 0 {
                return Effects::none();
            }
            match state {
                LifecycleState::Configuring { output } => {
                    let output = *output;
                    let input_rects = subtract_holes((width, height), holes);
                    *state = LifecycleState::Mapped {
                        output,
                        size: (width, height),
                        committed_rects: input_rects.clone(),
                    };
                    Effects::one(LifecycleEffect::Map { width, height, input_rects })
                }
                LifecycleState::Mapped { size, committed_rects, .. } => {
                    let next_size = (width, height);
                    let input_rects = subtract_holes(next_size, holes);
                    if *size == next_size && *committed_rects == input_rects {
                        return Effects::none();
                    }
                    *size = next_size;
                    *committed_rects = input_rects.clone();
                    Effects::one(LifecycleEffect::Resize { width, height, input_rects })
                }
                LifecycleState::Inactive | LifecycleState::Ended => Effects::none(),
            }
        }
        LifecycleEvent::Sync {
            overlay_ready,
            output,
            holes,
            protocols_available,
        } => {
            if matches!(state, LifecycleState::Ended) {
                return Effects::none();
            }
            let want = match (overlay_ready, output, holes) {
                (true, Some(out), Some(holes)) => Some((out, holes)),
                _ => None,
            };
            match (&mut *state, want) {
                (LifecycleState::Inactive, Some((out, _))) if protocols_available => {
                    *state = LifecycleState::Configuring { output: out };
                    Effects::one(LifecycleEffect::Create { output: out })
                }
                (LifecycleState::Inactive, _) => Effects::none(),
                (LifecycleState::Configuring { .. } | LifecycleState::Mapped { .. }, None) => {
                    *state = LifecycleState::Inactive;
                    Effects::one(LifecycleEffect::Destroy)
                }
                (LifecycleState::Configuring { output: cur }, Some((out, _))) => {
                    if *cur == out {
                        Effects::none()
                    } else if protocols_available {
                        *state = LifecycleState::Configuring { output: out };
                        Effects::two(LifecycleEffect::Destroy, LifecycleEffect::Create { output: out })
                    } else {
                        *state = LifecycleState::Inactive;
                        Effects::one(LifecycleEffect::Destroy)
                    }
                }
                (LifecycleState::Mapped { output: cur, size, committed_rects }, Some((out, holes))) => {
                    if *cur != out {
                        if protocols_available {
                            *state = LifecycleState::Configuring { output: out };
                            Effects::two(LifecycleEffect::Destroy, LifecycleEffect::Create { output: out })
                        } else {
                            *state = LifecycleState::Inactive;
                            Effects::one(LifecycleEffect::Destroy)
                        }
                    } else {
                        let input_rects = subtract_holes(*size, holes);
                        if *committed_rects == input_rects {
                            Effects::none()
                        } else {
                            *committed_rects = input_rects.clone();
                            Effects::one(LifecycleEffect::UpdateRegion { input_rects })
                        }
                    }
                }
                (LifecycleState::Ended, _) => Effects::none(),
            }
        }
    }
}

/// Active pointer/touch contact tracking on the catcher surface.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
enum Contact {
    #[default]
    Idle,
    /// Exactly one pointer button is held on the catcher (started outside holes), with no touch.
    PointerArmed { button: PointerButton, pos: (f32, f32) },
    /// Exactly one touch contact is active on the catcher (started outside holes), with no pointer button.
    TouchArmed { id: i32, pos: (f32, f32) },
    /// Current gesture was invalidated (started in a hole, multi-button, multi-touch, cross-modality,
    /// or covered by updated holes / resize): ignore releases until every active button and touch ends.
    Cancelled { buttons: Vec<PointerButton>, touches: Vec<i32> },
}

/// Pure gesture state machine for the outside-press catcher surface.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) struct GestureState {
    hover: Option<(f32, f32)>,
    contact: Contact,
}

#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl GestureState {
    /// True when `id` belongs to a touch contact that started on the catcher surface.
    pub(crate) fn owns_touch(&self, id: i32) -> bool {
        match &self.contact {
            Contact::TouchArmed { id: armed, .. } => *armed == id,
            Contact::Cancelled { touches, .. } => touches.contains(&id),
            Contact::Idle | Contact::PointerArmed { .. } => false,
        }
    }
}

/// Input event to the catcher's gesture state machine.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum GestureEvent {
    PointerEnter { x: f32, y: f32 },
    PointerMotion { x: f32, y: f32 },
    PointerLeave,
    PointerButton { button: PointerButton, pressed: bool },
    TouchDown { id: i32, x: f32, y: f32 },
    TouchMotion { id: i32, x: f32, y: f32 },
    TouchUp { id: i32 },
    TouchCancel,
    /// `set_outside` updated the holes (or catcher resized): cancel an in-flight press only if its
    /// position is no longer outside the updated holes/bounds, keeping pointer hover intact.
    Invalidate,
    /// Catcher destroyed, overlay hid, or seat lost: clear hover and all contacts.
    Reset,
}

/// Output of the catcher gesture state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum GestureEffect {
    Press(PointerButton),
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn collapse_cancelled(contact: &mut Contact) {
    if let Contact::Cancelled { buttons, touches } = contact
        && buttons.is_empty()
        && touches.is_empty()
    {
        *contact = Contact::Idle;
    }
}

/// Advances `state` on `event` against the catcher's current `bounds` and `grown_holes`.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn step_gesture(
    state: &mut GestureState,
    event: GestureEvent,
    bounds: (u32, u32),
    grown_holes: &[[i32; 4]],
) -> Effects<GestureEffect> {
    match event {
        GestureEvent::PointerEnter { x, y } => {
            state.hover = Some((x, y));
            if let Contact::PointerArmed { pos, .. } = &mut state.contact {
                *pos = (x, y);
            }
            Effects::none()
        }
        GestureEvent::PointerMotion { x, y } => {
            state.hover = Some((x, y));
            if let Contact::PointerArmed { pos, .. } = &mut state.contact {
                *pos = (x, y);
            }
            Effects::none()
        }
        GestureEvent::PointerLeave => {
            state.hover = None;
            match &mut state.contact {
                Contact::PointerArmed { .. } => {
                    state.contact = Contact::Idle;
                }
                Contact::Cancelled { buttons, .. } => {
                    buttons.clear();
                    collapse_cancelled(&mut state.contact);
                }
                Contact::Idle | Contact::TouchArmed { .. } => {}
            }
            Effects::none()
        }
        GestureEvent::PointerButton { button, pressed: true } => {
            let Some((x, y)) = state.hover else {
                return Effects::none();
            };
            match &mut state.contact {
                Contact::Idle => {
                    if point_outside_holes(bounds, grown_holes, x, y) {
                        state.contact = Contact::PointerArmed { button, pos: (x, y) };
                    } else {
                        state.contact = Contact::Cancelled { buttons: vec![button], touches: Vec::new() };
                    }
                }
                Contact::PointerArmed { button: first, .. } => {
                    let mut buttons = vec![*first];
                    push_unique(&mut buttons, button);
                    state.contact = Contact::Cancelled { buttons, touches: Vec::new() };
                }
                Contact::TouchArmed { id, .. } => {
                    state.contact = Contact::Cancelled { buttons: vec![button], touches: vec![*id] };
                }
                Contact::Cancelled { buttons, .. } => {
                    push_unique(buttons, button);
                }
            }
            Effects::none()
        }
        GestureEvent::PointerButton { button, pressed: false } => match &mut state.contact {
            Contact::PointerArmed { button: armed, pos } if *armed == button => {
                let (x, y) = state.hover.unwrap_or(*pos);
                state.contact = Contact::Idle;
                if point_outside_holes(bounds, grown_holes, x, y) {
                    Effects::one(GestureEffect::Press(button))
                } else {
                    Effects::none()
                }
            }
            Contact::PointerArmed { button: armed, .. } => {
                // Release of an unrelated button cancels the in-flight press.
                state.contact = Contact::Cancelled { buttons: vec![*armed], touches: Vec::new() };
                Effects::none()
            }
            Contact::Cancelled { buttons, .. } => {
                buttons.retain(|b| *b != button);
                collapse_cancelled(&mut state.contact);
                Effects::none()
            }
            Contact::Idle | Contact::TouchArmed { .. } => Effects::none(),
        },
        GestureEvent::TouchDown { id, x, y } => {
            match &mut state.contact {
                Contact::Idle => {
                    if point_outside_holes(bounds, grown_holes, x, y) {
                        state.contact = Contact::TouchArmed { id, pos: (x, y) };
                    } else {
                        state.contact = Contact::Cancelled { buttons: Vec::new(), touches: vec![id] };
                    }
                }
                Contact::TouchArmed { id: first, .. } => {
                    let mut touches = vec![*first];
                    push_unique(&mut touches, id);
                    state.contact = Contact::Cancelled { buttons: Vec::new(), touches };
                }
                Contact::PointerArmed { button, .. } => {
                    state.contact = Contact::Cancelled { buttons: vec![*button], touches: vec![id] };
                }
                Contact::Cancelled { touches, .. } => {
                    push_unique(touches, id);
                }
            }
            Effects::none()
        }
        GestureEvent::TouchMotion { id, x, y } => {
            if let Contact::TouchArmed { id: armed, pos } = &mut state.contact
                && *armed == id
            {
                *pos = (x, y);
            }
            Effects::none()
        }
        GestureEvent::TouchUp { id } => match &mut state.contact {
            Contact::TouchArmed { id: armed, pos } if *armed == id => {
                let (x, y) = *pos;
                state.contact = Contact::Idle;
                if point_outside_holes(bounds, grown_holes, x, y) {
                    Effects::one(GestureEffect::Press(PointerButton::Primary))
                } else {
                    Effects::none()
                }
            }
            Contact::Cancelled { touches, .. } => {
                touches.retain(|&t| t != id);
                collapse_cancelled(&mut state.contact);
                Effects::none()
            }
            Contact::Idle | Contact::PointerArmed { .. } | Contact::TouchArmed { .. } => Effects::none(),
        },
        GestureEvent::TouchCancel => {
            match &mut state.contact {
                Contact::TouchArmed { .. } => {
                    state.contact = Contact::Idle;
                }
                Contact::Cancelled { touches, .. } => {
                    touches.clear();
                    collapse_cancelled(&mut state.contact);
                }
                Contact::Idle | Contact::PointerArmed { .. } => {}
            }
            Effects::none()
        }
        GestureEvent::Invalidate => {
            match &state.contact {
                Contact::PointerArmed { button, pos } => {
                    if !point_outside_holes(bounds, grown_holes, pos.0, pos.1) {
                        state.contact = Contact::Cancelled { buttons: vec![*button], touches: Vec::new() };
                    }
                }
                Contact::TouchArmed { id, pos } => {
                    if !point_outside_holes(bounds, grown_holes, pos.0, pos.1) {
                        state.contact = Contact::Cancelled { buttons: Vec::new(), touches: vec![*id] };
                    }
                }
                Contact::Idle | Contact::Cancelled { .. } => {}
            }
            Effects::none()
        }
        GestureEvent::Reset => {
            state.hover = None;
            state.contact = Contact::Idle;
            Effects::none()
        }
    }
}

#[cfg(test)]
#[path = "outside_tests.rs"]
mod tests;
