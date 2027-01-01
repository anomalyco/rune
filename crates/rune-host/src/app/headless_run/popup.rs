//! Thread-local bridge connecting `rune-shell`'s simulated `PopupHost` to headless runtimes and
//! `rune-devtools`'s `--snap` compositor, `--script` router, and `--tree` serializer without
//! coupling those two crates.

/// Maximum queued synthetic popup input events kept on one thread between backend drains.
#[cfg(not(target_arch = "wasm32"))]
const MAX_HEADLESS_POPUP_INPUTS: usize = 4096;

/// Latest CPU-painted frame of an open simulated `PopupHost` popup on the current thread.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct HeadlessPopupSnapshot {
    pub host_id: u64,
    pub popup_id: u64,
    /// Root parent-window content-local logical rect `[x, y, width, height]` of the painted
    /// backing surface (including any `shadow_insets` bleed).
    pub surface_rect: [f32; 4],
    /// Physical pixel dimensions `(width, height)`.
    pub size_px: (u32, u32),
    /// Tightly packed straight sRGB RGBA8 bytes (`width * height * 4`).
    pub rgba: std::sync::Arc<[u8]>,
}

/// Identifies one simulated popup across all `PopupHost` instances on the current thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct HeadlessPopupKey {
    pub host_id: u64,
    pub popup_id: u64,
}

/// Hit-test match returned by [`hit_headless_popup`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct HeadlessPopupHit {
    pub key: HeadlessPopupKey,
    /// Top-left of the popup's backing surface (including `shadow_insets` bleed) in root
    /// parent-window logical points.
    pub surface_origin: (f32, f32),
}

/// Synthetic pointer or wheel event routed from a headless `--script` run to a simulated
/// `PopupHost` backend. Coordinates are popup surface-local logical points.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum HeadlessPopupInput {
    PointerMove {
        popup_id: u64,
        x: f32,
        y: f32,
    },
    PointerLeave {
        popup_id: u64,
    },
    PointerButton {
        popup_id: u64,
        x: f32,
        y: f32,
        button: crate::PointerButton,
        pressed: bool,
    },
    PointerWheel {
        popup_id: u64,
        x: f32,
        y: f32,
        wheel: crate::input::host_events::WheelInput,
    },
    OutsidePointerPress,
}

#[cfg(not(target_arch = "wasm32"))]
impl HeadlessPopupInput {
    const fn popup_id(self) -> Option<u64> {
        match self {
            Self::PointerMove { popup_id, .. }
            | Self::PointerLeave { popup_id }
            | Self::PointerButton { popup_id, .. }
            | Self::PointerWheel { popup_id, .. } => Some(popup_id),
            Self::OutsidePointerPress => None,
        }
    }
}

/// Serializer installed by `rune-devtools` when `--tree` is requested so mapped simulated popups
/// publish their element JSON translated into root parent-window logical points.
#[cfg(all(not(target_arch = "wasm32"), feature = "json"))]
#[doc(hidden)] pub type HeadlessPopupElementsFn =
    fn(&crate::runtime::RuntimeCore, (f32, f32), f32) -> Vec<rune_json::Value>;

/// Snapshot of one open mapped simulated popup's element tree for `--tree`.
#[cfg(all(not(target_arch = "wasm32"), feature = "json"))]
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct HeadlessPopupTree {
    pub host_id: u64,
    pub popup_id: u64,
    /// Root parent-window content-local logical rect `[x, y, width, height]` (excluding
    /// `shadow_insets` bleed).
    pub root_rect: [f32; 4],
    pub passive: bool,
    pub elements: Vec<rune_json::Value>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
enum HeadlessPopupTarget {
    Node {
        path: Box<str>,
        key: Option<Box<str>>,
        /// Visible centre in popup view points, or `(rect, within)` when clipped out.
        shown: Result<(f32, f32), ([f32; 4], [f32; 4])>,
    },
    Link {
        id: Box<str>,
        pt: (f32, f32),
    },
    Highlight {
        parent_path: Box<str>,
        key: Box<str>,
        pt: (f32, f32),
    },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
struct HeadlessPopupSurface {
    key: HeadlessPopupKey,
    root_rect: [f32; 4],
    surface_rect: [f32; 4],
    passive: bool,
    zoom: f32,
    targets: Vec<HeadlessPopupTarget>,
    #[cfg(feature = "json")]
    elements: Vec<rune_json::Value>,
}

#[cfg(not(target_arch = "wasm32"))]
impl HeadlessPopupSurface {
    fn to_window_point(&self, (vx, vy): (f32, f32)) -> (f32, f32) {
        (
            self.surface_rect[0] + vx * self.zoom,
            self.surface_rect[1] + vy * self.zoom,
        )
    }

    fn contains_window_point(&self, wx: f32, wy: f32) -> bool {
        let [x, y, w, h] = self.root_rect;
        wx.is_finite()
            && wy.is_finite()
            && x.is_finite()
            && y.is_finite()
            && w.is_finite()
            && h.is_finite()
            && w > 0.0
            && h > 0.0
            && wx >= x
            && wy >= y
            && wx < x + w
            && wy < y + h
    }

    fn find_target(&self, selector: &str) -> Option<Result<(f32, f32), ([f32; 4], [f32; 4])>> {
        if selector.is_empty() {
            return None;
        }
        let has_slash = selector.contains('/');
        for target in &self.targets {
            if let HeadlessPopupTarget::Node { path, key, shown } = target {
                let matched = &**path == selector
                    || rune_el::flight::selects(selector, path, key.as_deref())
                    || (has_slash
                        && (path
                            .strip_suffix(selector)
                            .is_some_and(|head| head.ends_with('/'))
                            || rune_el::runtime::element_path::keyed_suffix_matches(
                                path, selector,
                            )));
                if matched {
                    return Some(*shown);
                }
            }
        }
        for target in &self.targets {
            if let HeadlessPopupTarget::Link { id, pt } = target
                && &**id == selector
            {
                return Some(Ok(*pt));
            }
        }
        for target in &self.targets {
            if let HeadlessPopupTarget::Highlight { parent_path, key, pt } = target
                && rune_el::flight::selects_under(selector, parent_path, key)
            {
                return Some(Ok(*pt));
            }
        }
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(super) struct SavedHeadlessPopupScope {
    active: bool,
    capture: bool,
    viewport: Option<(f32, f32, f32)>,
    snapshots: Vec<HeadlessPopupSnapshot>,
    surfaces: Vec<HeadlessPopupSurface>,
    inputs: std::collections::VecDeque<(u64, HeadlessPopupInput)>,
    #[cfg(feature = "json")]
    elements_fn: Option<HeadlessPopupElementsFn>,
}

#[cfg(not(target_arch = "wasm32"))]
rune_core::tls::thread_local! {
    static HEADLESS_POPUP_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static HEADLESS_POPUP_VIEWPORT: std::cell::Cell<Option<(f32, f32, f32)>> = const { std::cell::Cell::new(None) };
    static HEADLESS_POPUP_CAPTURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static HEADLESS_POPUP_SNAPSHOTS: std::cell::RefCell<Vec<HeadlessPopupSnapshot>> = const { std::cell::RefCell::new(Vec::new()) };
    static HEADLESS_POPUP_SURFACES: std::cell::RefCell<Vec<HeadlessPopupSurface>> = const { std::cell::RefCell::new(Vec::new()) };
    static HEADLESS_POPUP_INPUTS: std::cell::RefCell<std::collections::VecDeque<(u64, HeadlessPopupInput)>> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    #[cfg(feature = "json")]
    static HEADLESS_POPUP_ELEMENTS_FN: std::cell::Cell<Option<HeadlessPopupElementsFn>> = const { std::cell::Cell::new(None) };
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn enter_headless_popup_scope(active: bool, capture: bool) -> SavedHeadlessPopupScope {
    SavedHeadlessPopupScope {
        active: HEADLESS_POPUP_ACTIVE.with(|slot| slot.replace(active)),
        capture: HEADLESS_POPUP_CAPTURE.with(|slot| slot.replace(capture)),
        viewport: HEADLESS_POPUP_VIEWPORT.with(|slot| slot.replace(None)),
        snapshots: HEADLESS_POPUP_SNAPSHOTS.with(|slot| std::mem::take(&mut *slot.borrow_mut())),
        surfaces: HEADLESS_POPUP_SURFACES.with(|slot| std::mem::take(&mut *slot.borrow_mut())),
        inputs: HEADLESS_POPUP_INPUTS.with(|slot| std::mem::take(&mut *slot.borrow_mut())),
        #[cfg(feature = "json")]
        elements_fn: HEADLESS_POPUP_ELEMENTS_FN.with(|slot| slot.replace(None)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn restore_headless_popup_scope(prev: SavedHeadlessPopupScope) {
    HEADLESS_POPUP_ACTIVE.with(|slot| slot.set(prev.active));
    HEADLESS_POPUP_CAPTURE.with(|slot| slot.set(prev.capture));
    HEADLESS_POPUP_VIEWPORT.with(|slot| slot.set(prev.viewport));
    HEADLESS_POPUP_SNAPSHOTS.with(|slot| *slot.borrow_mut() = prev.snapshots);
    HEADLESS_POPUP_SURFACES.with(|slot| *slot.borrow_mut() = prev.surfaces);
    HEADLESS_POPUP_INPUTS.with(|slot| *slot.borrow_mut() = prev.inputs);
    #[cfg(feature = "json")]
    HEADLESS_POPUP_ELEMENTS_FN.with(|slot| slot.set(prev.elements_fn));
}

/// Records the active headless window's `(width, height, scale)` on the current thread so newly
/// constructed `PopupHost` instances automatically adopt a simulated backend sized to it.
#[doc(hidden)] pub fn set_headless_popup_viewport(viewport: Option<(f32, f32, f32)>) {
    #[cfg(not(target_arch = "wasm32"))]
    HEADLESS_POPUP_VIEWPORT.with(|slot| slot.set(viewport));
    #[cfg(target_arch = "wasm32")]
    let _ = viewport;
}

/// Returns the active headless window's `(width, height, scale)` on the current thread, if any.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn headless_popup_viewport() -> Option<(f32, f32, f32)> {
    HEADLESS_POPUP_VIEWPORT.with(std::cell::Cell::get)
}

/// Scopes simulated-popup snapshot capture, surface inspection, input routing, and viewport state
/// for a single headless run.
#[must_use = "hold the guard for the duration of the headless snapshot run"]
#[doc(hidden)] pub struct HeadlessPopupCaptureGuard {
    #[cfg(not(target_arch = "wasm32"))]
    prev: SavedHeadlessPopupScope,
}

impl HeadlessPopupCaptureGuard {
    #[doc(hidden)] pub fn enter(capture: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                prev: enter_headless_popup_scope(true, capture),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = capture;
            Self {}
        }
    }
}

impl Drop for HeadlessPopupCaptureGuard {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        restore_headless_popup_scope(std::mem::take(&mut self.prev));
    }
}

/// True when the current thread is executing a headless run that tracks simulated popup surfaces
/// for `--script` routing, `--tree` inspection, or `--snap` compositing.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn headless_popup_bridge_active() -> bool {
    HEADLESS_POPUP_ACTIVE.with(std::cell::Cell::get)
}

/// True when the current thread is executing a headless run that wants simulated popup pixels
/// (such as `--snap`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn headless_popup_capture_enabled() -> bool {
    HEADLESS_POPUP_CAPTURE.with(std::cell::Cell::get)
}

/// Installs the `--tree` element serializer for the active [`HeadlessPopupCaptureGuard`] scope.
#[cfg(all(not(target_arch = "wasm32"), feature = "json"))]
#[doc(hidden)] pub fn set_headless_popup_elements_fn(f: Option<HeadlessPopupElementsFn>) {
    HEADLESS_POPUP_ELEMENTS_FN.with(|slot| slot.set(f));
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_popup_targets(rt: &crate::runtime::RuntimeCore) -> Vec<HeadlessPopupTarget> {
    let mut out = Vec::new();
    for i in rt.tree.walk_present() {
        if rt.subtree_exiting(i) || rt.subtree_unmounted(i) {
            continue;
        }
        let n = rt.tree.node(i);
        if let Some(shown) = rt.node_shown_point(i) {
            let path: &str = &n.path;
            out.push(HeadlessPopupTarget::Node {
                path: path.into(),
                key: n.key.as_deref().map(Into::into),
                shown,
            });
        }
        if let Some(text) = n.text() {
            for link in &text.cold.links {
                if !link.id.is_empty()
                    && let Some(pt) = rt.find_link(&link.id)
                {
                    out.push(HeadlessPopupTarget::Link {
                        id: link.id.as_str().into(),
                        pt,
                    });
                }
            }
            if !rt.tree.node_is_secure(i) {
                let parent_path: &str = &n.path;
                for h in &text.cold.highlights {
                    if let Some(hk) = h.key.as_deref()
                        && let Some(pt) = rt.find_highlight(hk)
                    {
                        out.push(HeadlessPopupTarget::Highlight {
                            parent_path: parent_path.into(),
                            key: hk.into(),
                            pt,
                        });
                    }
                }
            }
        }
    }
    out
}

/// Inserts or updates a mapped simulated popup's geometry, key lookup targets, and optional
/// `--tree` elements in creation (back-to-front) order.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn publish_headless_popup_surface(
    host_id: u64,
    popup_id: u64,
    root_rect: [f32; 4],
    surface_rect: [f32; 4],
    passive: bool,
    rt: &crate::runtime::RuntimeCore,
) {
    let raw_zoom = rt.zoom();
    let zoom = if raw_zoom.is_finite() && raw_zoom > 0.0 {
        raw_zoom
    } else {
        1.0
    };
    let targets = collect_popup_targets(rt);
    #[cfg(feature = "json")]
    let elements = HEADLESS_POPUP_ELEMENTS_FN
        .with(std::cell::Cell::get)
        .map_or_else(Vec::new, |f| f(rt, (surface_rect[0], surface_rect[1]), zoom));
    let surface = HeadlessPopupSurface {
        key: HeadlessPopupKey { host_id, popup_id },
        root_rect,
        surface_rect,
        passive,
        zoom,
        targets,
        #[cfg(feature = "json")]
        elements,
    };
    HEADLESS_POPUP_SURFACES.with(|slot| {
        let mut list = slot.borrow_mut();
        if let Some(existing) = list.iter_mut().find(|s| s.key == surface.key) {
            *existing = surface;
        } else {
            list.push(surface);
        }
    });
}

/// True when at least one mapped simulated popup surface is tracked on this thread.
#[doc(hidden)] pub fn has_headless_popup_surfaces() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { HEADLESS_POPUP_SURFACES.with(|slot| !slot.borrow().is_empty()) }
    #[cfg(target_arch = "wasm32")]
    { false }
}

/// True when any open mapped simulated popup on this thread contains a live element matching `key`.
#[doc(hidden)] pub fn headless_popup_has_key(key: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        HEADLESS_POPUP_SURFACES.with(|slot| {
            slot.borrow()
                .iter()
                .rev()
                .any(|s| s.find_target(key).is_some())
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = key;
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn popup_not_shown_err(
    key: &str,
    surface: &HeadlessPopupSurface,
    r: [f32; 4],
    within: [f32; 4],
) -> String {
    let (rx, ry) = surface.to_window_point((r[0], r[1]));
    let (rw, rh) = (r[2] * surface.zoom, r[3] * surface.zoom);
    let (wx0, wy0) = surface.to_window_point((within[0], within[1]));
    let ww = (within[2] - within[0]).max(0.0) * surface.zoom;
    let wh = (within[3] - within[1]).max(0.0) * surface.zoom;
    format!(
        "the element with key {key:?} is not shown: its box [{rx}, {ry}, {rw}, {rh}] (x, y, width, height) lies outside what is drawn of the popup [{wx0}, {wy0}, {ww}, {wh}]; scroll it into view first, or aim at a point with \"x\" and \"y\"",
    )
}

/// Searches open mapped simulated popups (topmost first) for a live element matching `key`.
///
/// Returns `None` when no open popup contains `key`, `Some(Ok((wx, wy)))` with the shown centre in
/// root parent-window logical points, or `Some(Err(msg))` when the topmost matching element is
/// clipped completely outside its popup.
#[doc(hidden)] pub fn find_headless_popup_shown(key: &str) -> Option<Result<(f32, f32), String>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        HEADLESS_POPUP_SURFACES.with(|slot| {
            let list = slot.borrow();
            for surface in list.iter().rev() {
                if let Some(found) = surface.find_target(key) {
                    return Some(match found {
                        Ok(pt) => Ok(surface.to_window_point(pt)),
                        Err((r, within)) => Err(popup_not_shown_err(key, surface, r, within)),
                    });
                }
            }
            None
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = key;
        None
    }
}

/// Returns the topmost mapped, non-passive simulated popup whose logical rect contains root
/// parent-window point `(wx, wy)`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn hit_headless_popup(wx: f32, wy: f32) -> Option<HeadlessPopupHit> {
    HEADLESS_POPUP_SURFACES.with(|slot| {
        slot.borrow()
            .iter()
            .rev()
            .find(|s| !s.passive && s.contains_window_point(wx, wy))
            .map(|s| HeadlessPopupHit {
                key: s.key,
                surface_origin: (s.surface_rect[0], s.surface_rect[1]),
            })
    })
}

/// Returns `key`'s backing-surface origin in root parent-window logical points if the popup is
/// still open and mapped.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn headless_popup_surface_origin(key: HeadlessPopupKey) -> Option<(f32, f32)> {
    HEADLESS_POPUP_SURFACES.with(|slot| {
        slot.borrow()
            .iter()
            .find(|s| s.key == key)
            .map(|s| (s.surface_rect[0], s.surface_rect[1]))
    })
}

/// Enqueues a synthetic input event for simulated popup host `host_id`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn push_headless_popup_input(host_id: u64, input: HeadlessPopupInput) {
    HEADLESS_POPUP_INPUTS.with(|slot| {
        let mut list = slot.borrow_mut();
        if list.len() >= MAX_HEADLESS_POPUP_INPUTS {
            let _ = list.pop_front();
        }
        list.push_back((host_id, input));
    });
}

/// Enqueues [`HeadlessPopupInput::OutsidePointerPress`] once for every simulated popup host that
/// currently owns at least one open mapped popup, optionally skipping `except_host`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn broadcast_headless_popup_outside_press(except_host: Option<u64>) {
    let mut hosts: Vec<u64> = Vec::new();
    HEADLESS_POPUP_SURFACES.with(|slot| {
        for s in slot.borrow().iter() {
            if Some(s.key.host_id) != except_host && !hosts.contains(&s.key.host_id) {
                hosts.push(s.key.host_id);
            }
        }
    });
    for host_id in hosts {
        push_headless_popup_input(host_id, HeadlessPopupInput::OutsidePointerPress);
    }
}

/// Drains all queued synthetic input events targeted at simulated popup host `host_id` in FIFO
/// order.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn take_headless_popup_inputs(host_id: u64) -> Vec<HeadlessPopupInput> {
    HEADLESS_POPUP_INPUTS.with(|slot| {
        let mut list = slot.borrow_mut();
        if list.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        list.retain(|&(hid, input)| {
            if hid == host_id {
                out.push(input);
                false
            } else {
                true
            }
        });
        out
    })
}

/// True when any simulated popup host on this thread still has undrained synthetic input events.
#[doc(hidden)] pub fn has_pending_headless_popup_inputs() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { HEADLESS_POPUP_INPUTS.with(|slot| !slot.borrow().is_empty()) }
    #[cfg(target_arch = "wasm32")]
    { false }
}

/// Returns the latest `--tree` snapshots for all open mapped simulated popups in creation
/// (back-to-front) order.
#[cfg(all(not(target_arch = "wasm32"), feature = "json"))]
#[doc(hidden)] pub fn headless_popup_trees() -> Vec<HeadlessPopupTree> {
    if HEADLESS_POPUP_ELEMENTS_FN.with(std::cell::Cell::get).is_none() {
        return Vec::new();
    }
    HEADLESS_POPUP_SURFACES.with(|slot| {
        slot.borrow()
            .iter()
            .map(|s| HeadlessPopupTree {
                host_id: s.key.host_id,
                popup_id: s.key.popup_id,
                root_rect: s.root_rect,
                passive: s.passive,
                elements: s.elements.clone(),
            })
            .collect()
    })
}

/// Inserts or updates a simulated popup's latest painted frame in creation (back-to-front) order.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn upsert_headless_popup_snapshot(snapshot: HeadlessPopupSnapshot) {
    HEADLESS_POPUP_SNAPSHOTS.with(|slot| {
        let mut list = slot.borrow_mut();
        if let Some(existing) = list
            .iter_mut()
            .find(|s| s.host_id == snapshot.host_id && s.popup_id == snapshot.popup_id)
        {
            *existing = snapshot;
        } else {
            list.push(snapshot);
        }
    });
}

/// Removes a single dismissed simulated popup's snapshot, surface metadata, and queued inputs.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn remove_headless_popup_snapshot(host_id: u64, popup_id: u64) {
    HEADLESS_POPUP_SNAPSHOTS.with(|slot| {
        slot.borrow_mut()
            .retain(|s| !(s.host_id == host_id && s.popup_id == popup_id));
    });
    HEADLESS_POPUP_SURFACES.with(|slot| {
        slot.borrow_mut()
            .retain(|s| !(s.key.host_id == host_id && s.key.popup_id == popup_id));
    });
    HEADLESS_POPUP_INPUTS.with(|slot| {
        slot.borrow_mut()
            .retain(|&(hid, input)| !(hid == host_id && input.popup_id() == Some(popup_id)));
    });
}

/// Removes all snapshots, surface metadata, and queued inputs owned by `host_id` on shutdown or
/// drop.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn remove_headless_popup_host(host_id: u64) {
    HEADLESS_POPUP_SNAPSHOTS.with(|slot| {
        slot.borrow_mut().retain(|s| s.host_id != host_id);
    });
    HEADLESS_POPUP_SURFACES.with(|slot| {
        slot.borrow_mut().retain(|s| s.key.host_id != host_id);
    });
    HEADLESS_POPUP_INPUTS.with(|slot| {
        slot.borrow_mut().retain(|&(hid, _)| hid != host_id);
    });
}

/// True when at least one open simulated popup has published a snapshot on this thread.
#[doc(hidden)] pub fn has_headless_popup_snapshots() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { HEADLESS_POPUP_SNAPSHOTS.with(|slot| !slot.borrow().is_empty()) }
    #[cfg(target_arch = "wasm32")]
    { false }
}

/// Alpha-composites every open simulated popup snapshot on this thread (in creation order,
/// back-to-front) over a straight sRGB RGBA8 `dst` buffer of size `dst_w × dst_h` at `scale`.
#[doc(hidden)] pub fn composite_headless_popups_rgba8(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    scale: f32,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (dst, dst_w, dst_h, scale);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if dst_w == 0 || dst_h == 0 || !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let expected = (dst_w as usize).saturating_mul(dst_h as usize).saturating_mul(4);
        if dst.len() < expected {
            return;
        }
        HEADLESS_POPUP_SNAPSHOTS.with(|slot| {
            let list = slot.borrow();
            for snap in list.iter() {
                blend_popup_snapshot(dst, dst_w, dst_h, scale, snap);
            }
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn blend_popup_snapshot(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    scale: f32,
    snap: &HeadlessPopupSnapshot,
) {
    let (sw, sh) = snap.size_px;
    if sw == 0 || sh == 0 {
        return;
    }
    let src_expected = (sw as usize).saturating_mul(sh as usize).saturating_mul(4);
    if snap.rgba.len() < src_expected {
        return;
    }
    let [rx, ry, rw, rh] = snap.surface_rect;
    if !rx.is_finite() || !ry.is_finite() || !rw.is_finite() || !rh.is_finite() || rw <= 0.0 || rh <= 0.0 {
        return;
    }
    let x0 = (rx * scale).round() as i64;
    let y0 = (ry * scale).round() as i64;
    let tw = (rw * scale).round().max(1.0) as i64;
    let th = (rh * scale).round().max(1.0) as i64;
    let clip_x0 = x0.max(0);
    let clip_y0 = y0.max(0);
    let clip_x1 = (x0 + tw).min(i64::from(dst_w));
    let clip_y1 = (y0 + th).min(i64::from(dst_h));
    if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
        return;
    }
    let same_size = tw == i64::from(sw) && th == i64::from(sh);
    let dst_stride = dst_w as usize * 4;
    let src_stride = sw as usize * 4;
    for dy in clip_y0..clip_y1 {
        let rel_y = (dy - y0) as u64;
        let sy = if same_size {
            rel_y as usize
        } else {
            ((rel_y * u64::from(sh)) / (th as u64)).min(u64::from(sh - 1)) as usize
        };
        let d_row = dy as usize * dst_stride;
        let s_row = sy * src_stride;
        for dx in clip_x0..clip_x1 {
            let rel_x = (dx - x0) as u64;
            let sx = if same_size {
                rel_x as usize
            } else {
                ((rel_x * u64::from(sw)) / (tw as u64)).min(u64::from(sw - 1)) as usize
            };
            let si = s_row + sx * 4;
            let sa = snap.rgba[si + 3];
            if sa == 0 {
                continue;
            }
            let di = d_row + dx as usize * 4;
            if sa == 255 {
                dst[di..di + 4].copy_from_slice(&snap.rgba[si..si + 4]);
                continue;
            }
            let sa_f = f32::from(sa) / 255.0;
            let da_f = f32::from(dst[di + 3]) / 255.0;
            let inv_sa = 1.0 - sa_f;
            let out_a = sa_f + da_f * inv_sa;
            if out_a <= 0.0 {
                continue;
            }
            let inv_out_a = 1.0 / out_a;
            for c in 0..3 {
                let sc = f32::from(snap.rgba[si + c]);
                let dc = f32::from(dst[di + c]);
                dst[di + c] = ((sc * sa_f + dc * da_f * inv_sa) * inv_out_a)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            dst[di + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}
