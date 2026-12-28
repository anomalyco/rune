//! Wayland synchronized `wl_subsurface` container host on `SharedGlobals`.
//!
//! Each attached slot owns a `wl_surface` created on winit's shared `wl_display` via
//! `SharedGlobals`, and attaches/detaches a synchronized `wl_subsurface` (`set_sync`) as the slot
//! transitions between visible and hidden states:
//!
//! - While unmounted, behind a modal, partially clipped (unless opted into
//!   `NativeView::set_self_clipped`), or intersected by any non-modal occluder, the
//!   `wl_subsurface` is destroyed (unmapping the surface immediately) and an empty input
//!   `wl_region` is applied, while the underlying `wl_surface` stays live so `is_backed()` and
//!   `in_window()` remain `true`. Self-clipped slots stay mapped at the visible clip origin with
//!   a clip-sized input `wl_region` while the embedder crops its own buffer or `wp_viewport`.
//! - Rune never attaches `wp_viewport` to the exposed `wl_surface`, avoiding protocol conflicts
//!   with embedder-managed viewports.
//! - GTK / WebKitGTK opens its own private `wl_display` connection and is not supported by raw
//!   `wl_subsurface` in v1.

use std::ptr::NonNull;
use std::sync::Arc;

use rune_wayland::backend::ObjectId;
use rune_wayland::Proxy;
use rune_wayland::protocol::wl_subsurface::WlSubsurface;
use rune_wayland::protocol::wl_surface::WlSurface;
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{
    HandleError, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};

use crate::platform::layer_shell::SharedGlobals;

use super::plan::{WaylandAppliedState, WaylandStackAnchor, WaylandStackOp, wayland_stack_steps};

/// A detached or replaced Wayland `wl_surface` whose `wl_subsurface` has already been destroyed
/// (unmapping it immediately with an empty input region), kept alive inside
/// [`super::backend::Backend`] until `Backend::drop` so any `WindowHandle<'_>` or
/// `DisplayHandle<'_>` borrowed from `&NativeView` cannot dangle across interior mutation.
#[doc(hidden)] pub struct RetiredWaylandSurface {
    globals: Arc<SharedGlobals>,
    surface: Option<WlSurface>,
    // Declared last so `surface` and `globals` drop strictly before winit's owned `wl_display`
    // connection can disconnect.
    _owned_display: OwnedDisplayHandle,
}

impl RetiredWaylandSurface {
    #[doc(hidden)] pub fn destroy_now(&mut self) {
        let surf = self.surface.take();
        if self.globals.is_dead() {
            std::mem::forget(surf);
            return;
        }
        if let Some(surf) = surf {
            surf.destroy();
            self.globals.conn().flush().ok();
        }
    }
}

impl Drop for RetiredWaylandSurface {
    fn drop(&mut self) {
        self.destroy_now();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputRegion {
    Empty,
    Full,
    Clip(i32, i32),
}

/// Per-slot Wayland RAII container owning a `wl_surface` and optional active `wl_subsurface`
/// bound to a live parent `wl_surface` on winit's shared `wl_display`.
#[doc(hidden)] pub struct WaylandSlot {
    globals: Arc<SharedGlobals>,
    display: WaylandDisplayHandle,
    parent_ptr: usize,
    surface: Option<WlSurface>,
    subsurface: Option<WlSubsurface>,
    synced: bool,
    last_pos: Option<(i32, i32)>,
    last_input: Option<InputRegion>,
    // Declared last so `subsurface`, `surface`, and `globals` drop strictly before winit's owned
    // `wl_display` connection can disconnect, keeping borrowed `DisplayHandle` / `WindowHandle`
    // pointers valid for the entire lifetime of `Backend`.
    owned_display: OwnedDisplayHandle,
}

impl WaylandSlot {
    #[doc(hidden)] pub fn create(
        globals: Arc<SharedGlobals>,
        owned_display: OwnedDisplayHandle,
        display: WaylandDisplayHandle,
        parent_ptr: usize,
    ) -> Option<Self> {
        let surface = globals.create_native_view_surface()?;
        // Start non-interactive until the first visible frame maps the subsurface.
        apply_input_region(&globals, &surface, InputRegion::Empty);
        globals.conn().flush().ok();
        Some(Self {
            globals,
            display,
            parent_ptr,
            surface: Some(surface),
            subsurface: None,
            synced: false,
            last_pos: None,
            last_input: Some(InputRegion::Empty),
            owned_display,
        })
    }

    #[inline]
    #[doc(hidden)] pub fn is_alive(&self) -> bool {
        self.surface.is_some() && !self.globals.is_dead()
    }

    #[inline]
    #[doc(hidden)] pub fn is_in_parent(&self, parent_ptr: usize) -> bool {
        self.is_alive() && self.parent_ptr == parent_ptr
    }

    #[inline]
    #[doc(hidden)] pub fn surface(&self) -> Option<&WlSurface> {
        self.surface.as_ref()
    }

    #[inline]
    #[doc(hidden)] pub fn subsurface(&self) -> Option<&WlSubsurface> {
        self.subsurface.as_ref()
    }

    #[doc(hidden)] pub fn raw_display_handle(&self) -> Result<RawDisplayHandle, HandleError> {
        if !self.is_alive() {
            return Err(HandleError::Unavailable);
        }
        Ok(RawDisplayHandle::Wayland(self.display))
    }

    #[doc(hidden)] pub fn raw_window_handle(&self) -> Result<RawWindowHandle, HandleError> {
        if !self.is_alive() {
            return Err(HandleError::Unavailable);
        }
        let surface = self.surface.as_ref().ok_or(HandleError::Unavailable)?;
        let ptr = NonNull::new(surface.id().as_ptr().cast()).ok_or(HandleError::Unavailable)?;
        Ok(RawWindowHandle::Wayland(WaylandWindowHandle::new(ptr)))
    }

    /// Maps (attaching a synchronized `wl_subsurface` if hidden), positions, and updates the
    /// `wl_region` input mask for `next`.
    #[doc(hidden)] pub fn apply_visible(&mut self, parent: &WlSurface, next: &WaylandAppliedState) -> bool {
        if !self.is_alive() {
            return false;
        }
        let Some(surface) = self.surface.as_ref() else {
            return false;
        };
        let newly_attached = if self.subsurface.is_none() {
            let Some(sub) = self.globals.attach_subsurface(surface, parent) else {
                return false;
            };
            self.subsurface = Some(sub);
            // `SharedGlobals::attach_subsurface` puts the new subsurface in `set_sync()`.
            self.synced = true;
            true
        } else {
            false
        };
        let next_input = if !next.hit_enabled {
            InputRegion::Empty
        } else if let Some((w, h)) = next.input_clip {
            InputRegion::Clip(w, h)
        } else {
            InputRegion::Full
        };
        let pos_changed = newly_attached || self.last_pos != Some((next.x, next.y));
        let input_changed = newly_attached || self.last_input != Some(next_input);
        if (pos_changed || input_changed)
            && !self.synced
            && let Some(sub) = self.subsurface.as_ref()
        {
            sub.set_sync();
            self.synced = true;
        }
        if pos_changed {
            if let Some(sub) = self.subsurface.as_ref() {
                sub.set_position(next.x, next.y);
            }
            self.last_pos = Some((next.x, next.y));
        }
        if input_changed {
            apply_input_region(&self.globals, surface, next_input);
            self.last_input = Some(next_input);
        }
        true
    }

    /// Switches an active subsurface back to synchronized mode (`wl_subsurface.set_sync`) before
    /// staging stacking or geometry changes so they apply atomically with the parent commit.
    #[doc(hidden)] pub fn ensure_sync(&mut self) {
        if !self.synced
            && !self.globals.is_dead()
            && let Some(sub) = self.subsurface.as_ref()
        {
            sub.set_sync();
            self.synced = true;
        }
    }

    /// Switches an active synchronized subsurface to desynchronized mode
    /// (`wl_subsurface.set_desync`) after the parent surface commits, letting the embedder present
    /// independently while Rune is idle. Returns `true` when the request was sent.
    #[doc(hidden)] pub fn set_desync_if_synced(&mut self) -> bool {
        if self.synced
            && !self.globals.is_dead()
            && let Some(sub) = self.subsurface.as_ref()
        {
            sub.set_desync();
            self.synced = false;
            return true;
        }
        false
    }

    /// Unmaps the subsurface by destroying `wl_subsurface` and applying an empty input region
    /// while keeping `wl_surface` live (`in_window()` remains `true`).
    #[doc(hidden)] pub fn hide(&mut self) {
        self.synced = false;
        if self.globals.is_dead() {
            if let Some(sub) = self.subsurface.take() {
                std::mem::forget(sub);
            }
            self.last_pos = None;
            return;
        }
        if let Some(sub) = self.subsurface.take() {
            sub.destroy();
            self.last_pos = None;
        }
        if self.last_input != Some(InputRegion::Empty)
            && let Some(surface) = self.surface.as_ref()
        {
            apply_input_region(&self.globals, surface, InputRegion::Empty);
            self.last_input = Some(InputRegion::Empty);
        }
    }

    /// Unmaps and destroys `wl_subsurface` immediately (strictly before the parent `wl_surface`
    /// drops), returning the detached `wl_surface` in a [`RetiredWaylandSurface`] kept alive until
    /// `Backend::drop` so previously borrowed `WindowHandle<'_>` values remain valid for `&self`.
    #[doc(hidden)] pub fn retire(mut self) -> Option<RetiredWaylandSurface> {
        self.hide();
        let surf = self.surface.take();
        self.last_pos = None;
        self.last_input = None;
        if !self.globals.is_dead() {
            self.globals.conn().flush().ok();
        }
        surf.map(|surface| RetiredWaylandSurface {
            globals: Arc::clone(&self.globals),
            surface: Some(surface),
            _owned_display: self.owned_display.clone(),
        })
    }

    #[doc(hidden)] pub fn destroy_now(&mut self) {
        let sub = self.subsurface.take();
        let surf = self.surface.take();
        self.synced = false;
        self.last_pos = None;
        self.last_input = None;
        if self.globals.is_dead() {
            std::mem::forget(sub);
            std::mem::forget(surf);
            return;
        }
        if let Some(sub) = sub {
            sub.destroy();
        }
        if let Some(surf) = surf {
            surf.destroy();
        }
        self.globals.conn().flush().ok();
    }
}

impl Drop for WaylandSlot {
    fn drop(&mut self) {
        self.destroy_now();
    }
}

fn apply_input_region(globals: &SharedGlobals, surface: &WlSurface, region: InputRegion) {
    if globals.is_dead() {
        return;
    }
    match region {
        InputRegion::Full => surface.set_input_region(None),
        InputRegion::Empty => {
            if let Some(empty) = globals.create_region() {
                surface.set_input_region(Some(&empty));
                empty.destroy();
            }
        }
        InputRegion::Clip(w, h) => {
            if let Some(clip) = globals.create_region() {
                if w > 0 && h > 0 {
                    clip.add(0, 0, w, h);
                }
                surface.set_input_region(Some(&clip));
                clip.destroy();
            }
        }
    }
    // `set_input_region` is double-buffered on the subsurface; in synchronized mode this caches
    // the input region cleanly until the parent surface commits without touching any buffer.
    surface.commit();
}

/// Borrows the host's live parent `wl_surface` proxy on `globals.conn()`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn borrow_parent_surface(
    globals: &SharedGlobals,
    handle: WaylandWindowHandle,
) -> Option<WlSurface> {
    if globals.is_dead() {
        return None;
    }
    // SAFETY: `handle.surface` is a live `wl_surface` owned by winit's `Window` or an overlay
    // `LayerSurface`, and `NativeViews::detach_all` tears down all references strictly before
    // the owning `Window` or overlay `Backing` drops.
    let id =
        unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }
            .ok()?;
    WlSurface::from_id(globals.conn(), id).ok()
}

#[doc(hidden)] pub fn ensure_wayland_slot(
    inner: &super::super::NativeViewInner,
    globals: &Arc<SharedGlobals>,
    owned_display: &OwnedDisplayHandle,
    display: WaylandDisplayHandle,
    parent_ptr: usize,
) -> bool {
    let already = inner.backend.with_state(|st| {
        matches!(st, super::backend::BackendState::Wayland(slot) if slot.is_in_parent(parent_ptr))
    });
    if already {
        return true;
    }
    let Some(created) =
        WaylandSlot::create(Arc::clone(globals), owned_display.clone(), display, parent_ptr)
    else {
        return false;
    };
    inner.backend.replace_state(super::backend::BackendState::Wayland(created));
    true
}

/// Stacks visible Wayland subsurfaces in back-to-front paint order, placing `under` slots below
/// `parent` (`wl_subsurface.place_below`) and `above` slots above `parent`
/// (`wl_subsurface.place_above`), syncing each moved slot so stacking applies atomically with the
/// parent commit.
pub(super) fn stack_wayland_slots(
    parent: &WlSurface,
    states: &[WaylandAppliedState],
    visible: &[(std::rc::Rc<super::super::NativeViewInner>, WlSurface)],
) {
    debug_assert_eq!(states.len(), visible.len());
    for step in wayland_stack_steps(states) {
        let Some((inner, _)) = visible.get(step.index) else { continue };
        let (below, anchor) = match step.op {
            WaylandStackOp::PlaceBelow(a) => (true, a),
            WaylandStackOp::PlaceAbove(a) => (false, a),
        };
        let sibling = match anchor {
            WaylandStackAnchor::Parent => parent,
            WaylandStackAnchor::Slot(idx) => match visible.get(idx) {
                Some((_, surf)) => surf,
                None => continue,
            },
        };
        inner.backend.with_state_mut(|st| {
            if let super::backend::BackendState::Wayland(slot) = st {
                slot.ensure_sync();
                if let Some(sub) = slot.subsurface() {
                    if below { sub.place_below(sibling); } else { sub.place_above(sibling); }
                }
            }
        });
    }
}

/// Switches visible Wayland subsurfaces owned by `parent_ptr` to desynchronized mode after the
/// parent surface commits, flushing the shared connection only when at least one slot changed.
pub(super) fn desync_wayland_slots<'a>(
    globals: &SharedGlobals,
    parent_ptr: usize,
    slots: impl Iterator<Item = &'a std::rc::Weak<super::super::NativeViewInner>>,
) {
    if globals.is_dead() {
        return;
    }
    let mut changed = false;
    for weak in slots {
        let Some(inner) = weak.upgrade() else {
            continue;
        };
        changed |= inner.backend.with_state_mut(|st| match st {
            super::backend::BackendState::Wayland(slot) if slot.is_in_parent(parent_ptr) => {
                slot.set_desync_if_synced()
            }
            _ => false,
        });
    }
    if changed {
        globals.conn().flush().ok();
    }
}
