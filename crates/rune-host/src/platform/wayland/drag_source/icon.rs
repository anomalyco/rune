//! Wayland drag-icon surface layout, premultiplied ARGB8888 conversion, and `wl_shm` builder.
//!
//! Keeps pixel conversion, integer `buffer_scale` divisibility checks, and `wl_surface` v5+
//! `offset()` vs v1..v4 `attach(x, y)` placement math pure and cross-platform.

use rune_transfer::drag_out::DragImage;

/// Hard pixel dimension cap for a Wayland drag icon surface.
#[cfg(feature = "png")]
#[doc(hidden)] pub const MAX_ICON_DIM: u32 = 4096;

/// Hard decoded byte cap for a Wayland drag icon surface (64 MiB).
#[cfg(feature = "png")]
#[doc(hidden)] pub const MAX_ICON_BYTES: usize = 64 * 1024 * 1024;

/// How to apply the hotspot offset when attaching a buffer to a `wl_surface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AttachPlacement {
    /// `wl_surface` v1..=4: pass `(dx, dy)` directly to `wl_surface.attach(buf, dx, dy)`.
    AttachOffset { dx: i32, dy: i32 },
    /// `wl_surface` v5+: pass `(0, 0)` to `wl_surface.attach` and `(dx, dy)` to `wl_surface.offset`
    /// (non-zero `attach` offsets are a fatal `invalid_offset` protocol error on v5+).
    SurfaceOffset { dx: i32, dy: i32 },
}

/// Prepared premultiplied ARGB8888 drag icon ready for upload to `wl_shm`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PreparedIcon {
    pub width: u32,
    pub height: u32,
    pub argb8888: Vec<u8>,
    /// Integer `wl_surface.set_buffer_scale` fallback used when no `wp_viewport` is attached.
    pub buffer_scale: i32,
    /// Clamped logical destination size in surface coordinates (`1..=MAX_ICON_DIM`).
    pub logical_size: (i32, i32),
    /// Optional logical destination size for `wp_viewport.set_destination` when the buffer's
    /// natural size at `buffer_scale` does not match the requested logical dimensions. Always
    /// `None` unless `prepare_icon_with_viewport` was called with `has_viewporter: true`.
    pub viewport_size: Option<(i32, i32)>,
    pub offset: (i32, i32),
}

impl PreparedIcon {
    /// Logical destination to apply via `wp_viewport.set_destination` on a surface whose
    /// `wl_compositor` version is `compositor_version`. Falls back to `logical_size` on legacy
    /// `wl_compositor` v1..=2 where `wl_surface.set_buffer_scale` (v3+) cannot represent
    /// `buffer_scale > 1`.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub fn viewport_destination(&self, compositor_version: u32) -> Option<(i32, i32)> {
        self.viewport_size
            .or_else(|| (compositor_version < 3 && self.buffer_scale > 1).then_some(self.logical_size))
    }
}

/// Maps a logical `(dx, dy)` hotspot offset to `wl_surface.offset` on v5+ or
/// `wl_surface.attach(buf, dx, dy)` on v1..=4.
#[doc(hidden)] pub const fn attach_placement((dx, dy): (i32, i32), surface_version: u32) -> AttachPlacement {
    if surface_version >= 5 {
        AttachPlacement::SurfaceOffset { dx, dy }
    } else {
        AttachPlacement::AttachOffset { dx, dy }
    }
}

/// Integer `buffer_scale` supported by `width x height` at `window_scale`.
#[cfg_attr(not(any(feature = "png", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn integer_buffer_scale(width: u32, height: u32, window_scale: f32) -> i32 {
    if !window_scale.is_finite() || window_scale < 1.5 {
        return 1;
    }
    // Only apply integer buffer_scale when window_scale is effectively an integer >= 2 and
    // divides both buffer dimensions evenly.
    let rounded = window_scale.round();
    if (window_scale - rounded).abs() > 0.01 {
        return 1;
    }
    let s = rounded.clamp(1.0, 8.0) as u32;
    if s > 1 && width.is_multiple_of(s) && height.is_multiple_of(s) {
        s as i32
    } else {
        1
    }
}

/// Converts straight RGBA8 pixels to native-endian premultiplied Wayland `ARGB8888`.
#[cfg_attr(not(any(feature = "png", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn rgba_to_premultiplied_argb8888(rgba: &[u8]) -> Vec<u8> {
    crate::pixels::to_argb8888_premul(rgba)
}

/// Decodes `image` and computes its premultiplied ARGB8888 buffer, scale, and hotspot offset.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn prepare_icon(
    image: &DragImage,
    rect: [f32; 4],
    press: (f32, f32),
    window_scale: f32,
) -> Option<PreparedIcon> {
    prepare_icon_with_viewport(image, rect, press, window_scale, false)
}

/// Negates and rounds a finite hotspot coordinate in `f64`, clamping into
/// `[i32::MIN + 1, i32::MAX]` so extreme values such as `i32::MIN as f32` never overflow on
/// unary negation. Returns `None` for non-finite inputs.
#[cfg(feature = "png")]
#[doc(hidden)] pub fn negate_hotspot_coord(v: f64) -> Option<i32> {
    v.is_finite()
        .then(|| (-v).round().clamp(f64::from(i32::MIN + 1), f64::from(i32::MAX)) as i32)
}

/// Like [`prepare_icon`], additionally using `wp_viewport.set_destination` when
/// `has_viewporter` is true and fractional scaling or explicit [`DragImage::size`] cannot be
/// represented by an integer `wl_surface.set_buffer_scale`.
#[doc(hidden)] pub fn prepare_icon_with_viewport(
    image: &DragImage,
    rect: [f32; 4],
    press: (f32, f32),
    window_scale: f32,
    has_viewporter: bool,
) -> Option<PreparedIcon> {
    #[cfg(feature = "png")]
    {
        if !press.0.is_finite() || !press.1.is_finite() {
            return None;
        }
        if let Some((w, h)) = image.points()
            && (!w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0)
        {
            return None;
        }
        let decoded = crate::image::png_rgba8(image.png_data()).ok()?;
        let (width, height) = decoded.dimensions();
        if width == 0 || height == 0 || width > MAX_ICON_DIM || height > MAX_ICON_DIM {
            return None;
        }
        let byte_len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if byte_len > MAX_ICON_BYTES {
            return None;
        }
        let int_scale = integer_buffer_scale(width, height, window_scale);
        let eff_scale = if has_viewporter && window_scale.is_finite() && window_scale > 0.0 {
            window_scale
        } else {
            int_scale as f32
        };
        let natural_points = (width as f32 / eff_scale, height as f32 / eff_scale);
        let frame = image.frame(rect, press, natural_points);
        if !frame[0].is_finite()
            || !frame[1].is_finite()
            || !frame[2].is_finite()
            || !frame[3].is_finite()
            || frame[2] <= 0.0
            || frame[3] <= 0.0
        {
            return None;
        }
        let dst_w = frame[2].round().clamp(1.0, MAX_ICON_DIM as f32) as i32;
        let dst_h = frame[3].round().clamp(1.0, MAX_ICON_DIM as f32) as i32;
        let needs_viewport = has_viewporter
            && (width != (dst_w as u32).saturating_mul(int_scale as u32)
                || height != (dst_h as u32).saturating_mul(int_scale as u32));
        let buffer_scale = int_scale;
        let viewport_size = needs_viewport.then_some((dst_w, dst_h));
        let offset = match image.hotspot_point() {
            Some((x, y)) => {
                (negate_hotspot_coord(f64::from(x))?, negate_hotspot_coord(f64::from(y))?)
            }
            None => (
                negate_hotspot_coord(f64::from(press.0) - f64::from(frame[0]))?,
                negate_hotspot_coord(f64::from(press.1) - f64::from(frame[1]))?,
            ),
        };
        let argb8888 = rgba_to_premultiplied_argb8888(decoded.as_raw());
        Some(PreparedIcon {
            width,
            height,
            argb8888,
            buffer_scale,
            logical_size: (dst_w, dst_h),
            viewport_size,
            offset,
        })
    }
    #[cfg(not(feature = "png"))]
    {
        let _ = (image, rect, press, window_scale, has_viewporter);
        None
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod shm {
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

    use rune_wayland::QueueHandle;
    use rune_wayland::protocol::wl_buffer::WlBuffer;
    use rune_wayland::protocol::wl_compositor::WlCompositor;
    use rune_wayland::protocol::wl_shm::{Format, WlShm};
    use rune_wayland::protocol::wl_shm_pool::WlShmPool;
    use rune_wayland::protocol::wl_surface::WlSurface;
    use rune_wayland::{Dispatch, Proxy};
    use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
    use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;

    use super::PreparedIcon;

    /// Live `wl_surface` + optional `wp_viewport` + `wl_buffer` + `wl_shm_pool` owned by an
    /// active Wayland drag session. They stay alive until the drag ends so the compositor can read
    /// the buffer, and `viewport` is destroyed strictly before `surface`.
    #[doc(hidden)] pub struct DragIconSurface {
        pub surface: WlSurface,
        viewport: Option<WpViewport>,
        buffer: WlBuffer,
        pool: WlShmPool,
    }

    impl Drop for DragIconSurface {
        fn drop(&mut self) {
            if let Some(vp) = self.viewport.take() {
                vp.destroy();
            }
            self.surface.destroy();
            self.buffer.destroy();
            self.pool.destroy();
        }
    }

    #[allow(unsafe_code)]
    fn create_shm_fd(bytes: &[u8]) -> Option<OwnedFd> {
        let len = i32::try_from(bytes.len()).ok()?;
        if len <= 0 {
            return None;
        }
        let name = c"rune-drag-icon";
        // SAFETY: `memfd_create` creates a fresh anonymous close-on-exec memory fd.
        let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
        if raw < 0 {
            return None;
        }
        // SAFETY: `raw` is a newly created descriptor owned by `fd`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: extends anonymous memfd to `len` bytes.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            return None;
        }
        // SAFETY: maps `len` bytes read/write for copying pixels, then immediately unmaps.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                bytes.len(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        // SAFETY: `ptr` points to a valid `bytes.len()`-byte writable mapping.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            libc::munmap(ptr, bytes.len());
        }
        Some(fd)
    }

    /// Uploads `icon` into a `wl_shm` buffer on a `wl_surface` tagged with `surface_udata`,
    /// applying `wp_viewport.set_destination` when `viewporter` and `icon.viewport_size` are
    /// present so fractional scales and explicit logical sizes display at exact dimensions.
    #[doc(hidden)] pub fn build_icon_surface_with_viewport<D, U>(
        compositor: &WlCompositor,
        shm: &WlShm,
        viewporter: Option<&WpViewporter>,
        qh: &QueueHandle<D>,
        icon: &PreparedIcon,
        surface_udata: U,
    ) -> Option<DragIconSurface>
    where
        D: Dispatch<WlSurface, U>
            + Dispatch<WlShmPool, ()>
            + Dispatch<WlBuffer, ()>
            + Dispatch<WpViewport, ()>
            + 'static,
        U: Send + Sync + 'static,
    {
        let fd = create_shm_fd(&icon.argb8888)?;
        let byte_len = i32::try_from(icon.argb8888.len()).ok()?;
        let width = i32::try_from(icon.width).ok()?;
        let height = i32::try_from(icon.height).ok()?;
        let stride = width.checked_mul(4)?;
        let pool = shm.create_pool(fd.as_fd(), byte_len, qh, ());
        let buffer = pool.create_buffer(0, width, height, stride, Format::Argb8888, qh, ());
        let surface = compositor.create_surface(qh, surface_udata);
        let effective_viewport_size = icon.viewport_destination(surface.version());
        let viewport = viewporter
            .zip(effective_viewport_size)
            .filter(|&(_, (dst_w, dst_h))| dst_w > 0 && dst_h > 0)
            .map(|(vp_mgr, (dst_w, dst_h))| {
                let vp = vp_mgr.get_viewport(&surface, qh, ());
                vp.set_destination(dst_w, dst_h);
                vp
            });
        if viewport.is_none() && icon.buffer_scale > 1 && surface.version() >= 3 {
            surface.set_buffer_scale(icon.buffer_scale);
        }
        match super::attach_placement(icon.offset, surface.version()) {
            super::AttachPlacement::SurfaceOffset { dx, dy } => {
                surface.attach(Some(&buffer), 0, 0);
                if dx != 0 || dy != 0 {
                    surface.offset(dx, dy);
                }
            }
            super::AttachPlacement::AttachOffset { dx, dy } => {
                surface.attach(Some(&buffer), dx, dy);
            }
        }
        if surface.version() >= 4 {
            surface.damage_buffer(0, 0, width, height);
        } else if viewport.is_some()
            && let Some((dst_w, dst_h)) = effective_viewport_size
        {
            surface.damage(0, 0, dst_w, dst_h);
        } else {
            surface.damage(0, 0, width, height);
        }
        surface.commit();
        Some(DragIconSurface { surface, viewport, buffer, pool })
    }
}
