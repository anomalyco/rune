//! Wayland pointer cursors: `wp_cursor_shape_device_v1`, minimal XCursor theme fallback, and
//! custom RGBA `wl_buffer` cursors.

use rune_wayland::protocol::wl_pointer::WlPointer;
use rune_wayland::protocol::wl_shm::WlShm;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    self, Shape, WpCursorShapeDeviceV1,
};
use rune_wayland::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::{
    self, WpCursorShapeManagerV1,
};
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;

use crate::cursor::{Cursor, CursorIcon};
use crate::platform::wayland::{
    WaylandCursorPlan, pad_argb8888_buffer, plan_wayland_cursor_surface,
    rgba_to_padded_premultiplied_argb8888,
};

use super::shm::ShmBuffer;
use super::state::WaylandState;

/// Maps a [`CursorIcon`] to the Wayland `wp_cursor_shape_v1` protocol shape.
pub(crate) const fn cursor_icon_to_shape(icon: CursorIcon) -> Shape {
    match icon {
        CursorIcon::Default => Shape::Default,
        CursorIcon::ContextMenu => Shape::ContextMenu,
        CursorIcon::Help => Shape::Help,
        CursorIcon::Pointer => Shape::Pointer,
        CursorIcon::Progress => Shape::Progress,
        CursorIcon::Wait => Shape::Wait,
        CursorIcon::Cell => Shape::Cell,
        CursorIcon::Crosshair => Shape::Crosshair,
        CursorIcon::Text => Shape::Text,
        CursorIcon::VerticalText => Shape::VerticalText,
        CursorIcon::Alias => Shape::Alias,
        CursorIcon::Copy => Shape::Copy,
        CursorIcon::Move => Shape::Move,
        CursorIcon::NoDrop => Shape::NoDrop,
        CursorIcon::NotAllowed => Shape::NotAllowed,
        CursorIcon::Grab => Shape::Grab,
        CursorIcon::Grabbing => Shape::Grabbing,
        CursorIcon::EResize => Shape::EResize,
        CursorIcon::NResize => Shape::NResize,
        CursorIcon::NeResize => Shape::NeResize,
        CursorIcon::NwResize => Shape::NwResize,
        CursorIcon::SResize => Shape::SResize,
        CursorIcon::SeResize => Shape::SeResize,
        CursorIcon::SwResize => Shape::SwResize,
        CursorIcon::WResize => Shape::WResize,
        CursorIcon::EwResize => Shape::EwResize,
        CursorIcon::NsResize => Shape::NsResize,
        CursorIcon::NeswResize => Shape::NeswResize,
        CursorIcon::NwseResize => Shape::NwseResize,
        CursorIcon::ColResize => Shape::ColResize,
        CursorIcon::RowResize => Shape::RowResize,
        CursorIcon::AllScroll => Shape::AllScroll,
        CursorIcon::ZoomIn => Shape::ZoomIn,
        CursorIcon::ZoomOut => Shape::ZoomOut,
    }
}

#[cfg(test)]
pub(crate) use crate::unix::xcursor::parse_xcursor;
use crate::unix::xcursor::load_xcursor_icon;

/// Maximum number of themed XCursor `wl_buffer` allocations pooled per pointer seat.
pub(crate) const MAX_CACHED_CURSOR_BUFFERS: usize = 8;

/// Key identifying a pooled themed Wayland cursor buffer.
pub(crate) type CursorBufferKey = (CursorIcon, i32, WaylandCursorPlan);

#[derive(Debug)]
struct CursorBufferSlot<K, V> {
    key: K,
    value: V,
    last_used: u64,
}

/// Bounded per-seat LRU cursor buffer pool with a dedicated slot for the active custom cursor.
///
/// The slot matching `active_icon` is excluded from eviction while the pointer stays focused.
#[derive(Debug)]
pub(crate) struct LruCursorBufferCache<K, V> {
    /// Keeps the active custom cursor `wl_buffer` alive until replaced, focus is lost, or the
    /// pointer is destroyed.
    #[allow(dead_code)]
    custom: Option<V>,
    icons: Vec<CursorBufferSlot<K, V>>,
    active_icon: Option<K>,
    tick: u64,
}

/// Per-seat Wayland cursor `wl_buffer` pool holding the active custom cursor and up to
/// [`MAX_CACHED_CURSOR_BUFFERS`] recently used immutable themed XCursor buffers.
pub(crate) type CursorBufferCache = LruCursorBufferCache<CursorBufferKey, ShmBuffer>;

impl<K, V> Default for LruCursorBufferCache<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> LruCursorBufferCache<K, V> {
    /// Creates an empty cursor buffer pool without allocating heap storage.
    pub(crate) const fn new() -> Self {
        Self { custom: None, icons: Vec::new(), active_icon: None, tick: 0 }
    }

    /// Replaces the dedicated custom cursor buffer and clears any active themed-icon marker.
    pub(crate) fn set_custom(&mut self, buffer: V) {
        self.custom = Some(buffer);
        self.active_icon = None;
    }

    /// Drops any previously active custom cursor buffer after committing a themed icon slot.
    pub(crate) fn clear_custom(&mut self) {
        self.custom = None;
    }

    /// Drops the custom cursor buffer, every pooled themed-icon buffer, and the pool's backing
    /// allocation when pointer focus leaves or the pointer is destroyed.
    pub(crate) fn clear(&mut self) {
        self.custom = None;
        self.icons = Vec::new();
        self.active_icon = None;
    }
}

impl<K: Eq + Copy, V> LruCursorBufferCache<K, V> {
    /// Marks the matching pooled icon slot active and most-recently used, returning its immutable
    /// buffer reference when present.
    pub(crate) fn activate_icon(&mut self, key: K) -> Option<&V> {
        let slot = self.icons.iter_mut().find(|slot| slot.key == key)?;
        self.tick += 1;
        slot.last_used = self.tick;
        self.active_icon = Some(key);
        Some(&slot.value)
    }

    /// Inserts or replaces a pooled icon buffer, marks it active and most-recently used, drops any
    /// custom cursor buffer, and evicts the least-recently-used non-active slot once full.
    pub(crate) fn insert_icon(&mut self, key: K, value: V) {
        self.tick += 1;
        let tick = self.tick;
        if let Some(slot) = self.icons.iter_mut().find(|slot| slot.key == key) {
            slot.value = value;
            slot.last_used = tick;
        } else {
            if self.icons.len() >= MAX_CACHED_CURSOR_BUFFERS {
                let victim = self
                    .icons
                    .iter()
                    .enumerate()
                    .filter(|(_, slot)| self.active_icon != Some(slot.key))
                    .min_by_key(|(_, slot)| slot.last_used)
                    .or_else(|| {
                        self.icons
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, slot)| slot.last_used)
                    })
                    .map(|(idx, _)| idx);
                if let Some(idx) = victim {
                    self.icons.swap_remove(idx);
                }
            }
            self.icons.push(CursorBufferSlot { key, value, last_used: tick });
        }
        self.active_icon = Some(key);
        self.custom = None;
    }
}

fn commit_cursor_surface(
    pointer: &WlPointer,
    surface: &WlSurface,
    cursor_viewport: Option<&WpViewport>,
    buffer: &ShmBuffer,
    enter_serial: u32,
    plan: WaylandCursorPlan,
) {
    if surface.version() >= 3 {
        surface.set_buffer_scale(plan.buffer_scale);
    }
    if let Some(vp) = cursor_viewport {
        let (w, h) = plan.viewport_destination.unwrap_or((-1, -1));
        vp.set_destination(w, h);
    }
    surface.attach(Some(buffer.wl_buffer()), 0, 0);
    if surface.version() >= 4 {
        surface.damage_buffer(0, 0, plan.buffer_width, plan.buffer_height);
    } else {
        let (lw, lh) = plan.viewport_destination.unwrap_or((
            plan.buffer_width / plan.buffer_scale.max(1),
            plan.buffer_height / plan.buffer_scale.max(1),
        ));
        surface.damage(0, 0, lw.max(1), lh.max(1));
    }
    surface.commit();
    pointer.set_cursor(enter_serial, Some(surface), plan.hotspot_x, plan.hotspot_y);
}

/// Applies the requested cursor and visibility on `pointer` for `enter_serial`.
pub(crate) fn apply_pointer_cursor(
    pointer: &WlPointer,
    shape_device: Option<&WpCursorShapeDeviceV1>,
    cursor_surface: Option<&WlSurface>,
    cursor_viewport: Option<&WpViewport>,
    active_buffer: &mut CursorBufferCache,
    shm: Option<&WlShm>,
    qh: &QueueHandle<WaylandState>,
    enter_serial: u32,
    cursor: &Cursor,
    visible: bool,
    scale_factor: f64,
) {
    if !visible {
        pointer.set_cursor(enter_serial, None, 0, 0);
        return;
    }

    match cursor {
        Cursor::Icon(icon) => {
            if let Some(device) = shape_device {
                device.set_shape(enter_serial, cursor_icon_to_shape(*icon));
                return;
            }
            let (Some(surface), Some(shm)) = (cursor_surface, shm) else {
                return;
            };
            let xcursor_scale = if surface.version() >= 3
                && scale_factor.is_finite()
                && scale_factor > 0.0
            {
                (scale_factor.ceil() as i32).max(1)
            } else {
                1
            };
            if let Some(img) = load_xcursor_icon(*icon, xcursor_scale) {
                let plan = plan_wayland_cursor_surface(
                    img.width,
                    img.height,
                    img.xhot,
                    img.yhot,
                    scale_factor,
                    surface.version(),
                    cursor_viewport.is_some(),
                    false,
                );
                let key = (*icon, xcursor_scale, plan);
                if let Some(buf) = active_buffer.activate_icon(key) {
                    commit_cursor_surface(
                        pointer,
                        surface,
                        cursor_viewport,
                        buf,
                        enter_serial,
                        plan,
                    );
                    active_buffer.clear_custom();
                } else {
                    let padded;
                    let bytes: &[u8] =
                        if plan.buffer_width == img.width && plan.buffer_height == img.height {
                            &img.argb
                        } else {
                            padded = pad_argb8888_buffer(
                                &img.argb,
                                img.width,
                                img.height,
                                plan.buffer_width,
                                plan.buffer_height,
                            );
                            &padded
                        };
                    if let Ok(buf) = ShmBuffer::new_argb8888(
                        shm,
                        qh,
                        plan.buffer_width,
                        plan.buffer_height,
                        bytes,
                    ) {
                        commit_cursor_surface(
                            pointer,
                            surface,
                            cursor_viewport,
                            &buf,
                            enter_serial,
                            plan,
                        );
                        active_buffer.insert_icon(key, buf);
                    }
                }
            }
        }
        Cursor::Custom(custom) => {
            let (Some(surface), Some(shm)) = (cursor_surface, shm) else {
                return;
            };
            let src = custom.source();
            let src_w = i32::from(src.width());
            let src_h = i32::from(src.height());
            let plan = plan_wayland_cursor_surface(
                src_w,
                src_h,
                i32::from(src.hotspot_x()),
                i32::from(src.hotspot_y()),
                scale_factor,
                surface.version(),
                cursor_viewport.is_some(),
                true,
            );
            let buf_res = if plan.buffer_width == src_w && plan.buffer_height == src_h {
                ShmBuffer::from_rgba(shm, qh, src_w, src_h, src.rgba())
            } else {
                let argb = rgba_to_padded_premultiplied_argb8888(
                    src.rgba(),
                    src_w,
                    src_h,
                    plan.buffer_width,
                    plan.buffer_height,
                );
                ShmBuffer::new_argb8888(shm, qh, plan.buffer_width, plan.buffer_height, &argb)
            };
            if let Ok(buf) = buf_res {
                commit_cursor_surface(
                    pointer,
                    surface,
                    cursor_viewport,
                    &buf,
                    enter_serial,
                    plan,
                );
                active_buffer.set_custom(buf);
            }
        }
    }
}

impl Dispatch<WpCursorShapeManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpCursorShapeManagerV1,
        _event: wp_cursor_shape_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpCursorShapeDeviceV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpCursorShapeDeviceV1,
        _event: wp_cursor_shape_device_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
#[path = "cursor_tests.rs"]
mod tests;
