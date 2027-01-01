//! X11 floating drag-preview icon pixel preparation and click-through ARGB window.
//!
//! Pixel conversion, hotspot scaling, and visual selection are pure and cross-platform so unit
//! tests verify them on every host. The live override-redirect X11 window is gated behind
//! `#[cfg(x11)]`.

use rune_transfer::drag_out::DragImage;

/// Hard pixel dimension cap for an X11 floating drag preview window.
#[cfg(feature = "png")]
#[doc(hidden)] pub const MAX_ICON_DIM: u32 = 2048;

/// Hard decoded byte cap for an X11 drag preview window (16 MiB).
#[cfg(feature = "png")]
#[doc(hidden)] pub const MAX_ICON_BYTES: usize = 16 * 1024 * 1024;

/// Decoded premultiplied BGRA8 icon ready to upload to a 32-bit ARGB (or 24-bit BGRX) X11 pixmap.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PreparedX11Icon {
    pub width: u16,
    pub height: u16,
    /// Premultiplied B, G, R, A pixels in LSB-first X11 ZPixmap order.
    pub bgra_premul: Vec<u8>,
    /// Pointer hotspot offset in physical pixels from the icon's top-left corner.
    pub hotspot: (i16, i16),
}

/// Converts straight RGBA8 pixels to premultiplied BGRA8 (X11 32-bit TrueColor LSB-first).
#[cfg_attr(not(any(feature = "png", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn rgba_to_premultiplied_bgra(rgba: &[u8]) -> Vec<u8> {
    crate::pixels::to_bgra_premul(rgba)
}

/// Decodes `image` into a [`PreparedX11Icon`] with its physical hotspot offset.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn prepare_x11_icon(
    image: &DragImage,
    bounds: [f32; 4],
    press: (f32, f32),
    window_scale: f32,
) -> Option<PreparedX11Icon> {
    #[cfg(feature = "png")]
    {
        let decoded = crate::image::png_rgba8(image.png_data()).ok()?;
        let (w, h) = decoded.dimensions();
        if w == 0 || h == 0 || w > MAX_ICON_DIM || h > MAX_ICON_DIM {
            return None;
        }
        let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        if byte_len > MAX_ICON_BYTES {
            return None;
        }
        let scale = if window_scale.is_finite() && window_scale > 0.0 { window_scale } else { 1.0 };
        let natural_points = (w as f32 / scale, h as f32 / scale);
        let (hx, hy) = match image.hotspot_point() {
            Some((x, y)) => (
                (x * scale).round().clamp(0.0, w as f32) as i16,
                (y * scale).round().clamp(0.0, h as f32) as i16,
            ),
            None => {
                let [fx, fy, fw, fh] = image.frame(bounds, press, natural_points);
                (
                    (((press.0 - fx) / fw.max(1.0)) * w as f32).round().clamp(0.0, w as f32) as i16,
                    (((press.1 - fy) / fh.max(1.0)) * h as f32).round().clamp(0.0, h as f32) as i16,
                )
            }
        };
        let bgra_premul = rgba_to_premultiplied_bgra(decoded.as_raw());
        Some(PreparedX11Icon {
            width: w as u16,
            height: h as u16,
            bgra_premul,
            hotspot: (hx, hy),
        })
    }
    #[cfg(not(feature = "png"))]
    {
        let _ = (image, bounds, press, window_scale);
        None
    }
}

/// Computes the clamped X11 `INT16` top-left window origin placing an icon with `hotspot` under
/// `(root_x, root_y)` so `CreateWindow` and `ConfigureWindow` cannot wrap past `i16::MIN..=i16::MAX`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn icon_window_origin(
    root_x: i16,
    root_y: i16,
    hotspot: (i16, i16),
) -> (i16, i16) {
    (root_x.saturating_sub(hotspot.0), root_y.saturating_sub(hotspot.1))
}

/// Pure X11 visual entry for picking a 32-bit ARGB or 24-bit BGRX visual without a live X server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct VisualCandidate {
    pub visual_id: u32,
    pub depth: u8,
    pub true_color: bool,
    pub rgb_masks: (u32, u32, u32),
}

/// Picks a 32-bit ARGB TrueColor visual when available, otherwise falls back to a 24-bit TrueColor
/// visual with standard RGB masks.
#[doc(hidden)] pub fn choose_drag_visual(
    lsb_first: bool,
    visuals: &[VisualCandidate],
    root_visual: u32,
) -> Option<(u32, u8)> {
    if !lsb_first {
        return None;
    }
    if let Some(argb) = visuals.iter().find(|v| {
        v.depth == 32 && v.true_color && v.rgb_masks == (0x00ff_0000, 0x0000_ff00, 0x0000_00ff)
    }) {
        return Some((argb.visual_id, 32));
    }
    visuals
        .iter()
        .find(|v| {
            v.visual_id == root_visual
                && v.depth == 24
                && v.true_color
                && v.rgb_masks == (0x00ff_0000, 0x0000_ff00, 0x0000_00ff)
        })
        .map(|v| (v.visual_id, 24))
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod window {
    use rune_x11::{
        ConnectionError, XcbConn,
        shape::{SK, SO},
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ColormapAlloc, ConfigureWindowAux,
            CreateGCAux, CreateWindowAux, EventMask, ImageFormat, ImageOrder, PropMode, StackMode,
            VisualClass, WindowClass,
        },
    };

    use super::{PreparedX11Icon, VisualCandidate, choose_drag_visual, icon_window_origin};

    const PUT_IMAGE_HEADER: usize = 24;

    /// Floating click-through override-redirect X11 window showing a [`PreparedX11Icon`].
    #[doc(hidden)] pub struct DragIconWindow {
        window: u32,
        colormap: Option<u32>,
        depth: u8,
        hotspot: (i16, i16),
    }

    impl DragIconWindow {
        #[doc(hidden)] pub fn create(
            conn: &XcbConn,
            screen_index: usize,
            icon: &PreparedX11Icon,
            root_x: i16,
            root_y: i16,
        ) -> Option<Self> {
            let setup = conn.setup();
            let screen = setup.roots.get(screen_index)?;
            let visuals: Vec<VisualCandidate> = screen
                .allowed_depths
                .iter()
                .flat_map(|d| {
                    d.visuals.iter().map(move |v| VisualCandidate {
                        visual_id: v.visual_id,
                        depth: d.depth,
                        true_color: v.class == VisualClass::TRUE_COLOR,
                        rgb_masks: (v.red_mask, v.green_mask, v.blue_mask),
                    })
                })
                .collect();
            let (visual_id, depth) = choose_drag_visual(
                setup.image_byte_order == ImageOrder::LSB_FIRST,
                &visuals,
                screen.root_visual,
            )?;
            let has_pixmap_fmt = setup
                .pixmap_formats
                .iter()
                .any(|f| f.depth == depth && f.bits_per_pixel == 32);
            if !has_pixmap_fmt {
                return None;
            }
            let colormap = if visual_id != screen.root_visual {
                let cm = conn.generate_id().ok()?;
                conn.create_colormap(ColormapAlloc::NONE, cm, screen.root, visual_id).ok()?;
                Some(cm)
            } else {
                None
            };
            let window = conn.generate_id().ok()?;
            let mut aux = CreateWindowAux::new()
                .override_redirect(1)
                .save_under(1)
                .background_pixel(0)
                .border_pixel(0)
                .event_mask(EventMask::NO_EVENT);
            if let Some(cm) = colormap {
                aux = aux.colormap(cm);
            }
            let (x, y) = icon_window_origin(root_x, root_y, icon.hotspot);
            if conn
                .create_window(
                    depth,
                    window,
                    screen.root,
                    x,
                    y,
                    icon.width,
                    icon.height,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    visual_id,
                    &aux,
                )
                .is_err()
            {
                if let Some(cm) = colormap {
                    conn.free_colormap(cm).ok();
                }
                return None;
            }
            // Mark as EWMH DND window so compositors suppress focus/drop-shadow animations.
            if let (Ok(c_type), Ok(c_dnd)) = (
                conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE"),
                conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE_DND"),
            ) && let (Ok(r_type), Ok(r_dnd)) = (c_type.reply(), c_dnd.reply())
            {
                conn.change_property32(
                    PropMode::REPLACE,
                    window,
                    r_type.atom,
                    AtomEnum::ATOM,
                    &[r_dnd.atom],
                ).ok();
            }
            // Empty X SHAPE input region makes the drag preview completely click-through.
            conn.shape_rectangles(
                SO::SET,
                SK::INPUT,
                ClipOrdering::UNSORTED,
                window,
                0,
                0,
                &[],
            ).ok();
            // Upload pixels into a backing pixmap and bind as background_pixmap so the server
            // repaints automatically on moves with zero Expose round-trips.
            if !upload_background_pixmap(conn, window, depth, icon) {
                conn.destroy_window(window).ok();
                if let Some(cm) = colormap {
                    conn.free_colormap(cm).ok();
                }
                return None;
            }
            conn.map_window(window).ok();
            conn.clear_area(false, window, 0, 0, icon.width, icon.height).ok();
            conn.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).ok();
            Some(Self { window, colormap, depth, hotspot: icon.hotspot })
        }

        #[inline]
        #[doc(hidden)] pub fn xid(&self) -> u32 {
            self.window
        }

        #[doc(hidden)] pub fn move_to(
            &self,
            conn: &XcbConn,
            root_x: i16,
            root_y: i16,
        ) -> Result<(), ConnectionError> {
            let (x, y) = icon_window_origin(root_x, root_y, self.hotspot);
            conn.configure_window(
                self.window,
                &ConfigureWindowAux::new()
                    .x(i32::from(x))
                    .y(i32::from(y))
                    .stack_mode(StackMode::ABOVE),
            )?;
            Ok(())
        }

        /// Replaces this floating icon window's pixels, size, and hotspot in place and redraws it
        /// anchored under `(root_x, root_y)`.
        #[doc(hidden)] pub fn update(
            &mut self,
            conn: &XcbConn,
            icon: &PreparedX11Icon,
            root_x: i16,
            root_y: i16,
        ) -> Result<(), ConnectionError> {
            self.hotspot = icon.hotspot;
            let (x, y) = icon_window_origin(root_x, root_y, self.hotspot);
            conn.configure_window(
                self.window,
                &ConfigureWindowAux::new()
                    .x(i32::from(x))
                    .y(i32::from(y))
                    .width(u32::from(icon.width))
                    .height(u32::from(icon.height))
                    .stack_mode(StackMode::ABOVE),
            )?;
            if upload_background_pixmap(conn, self.window, self.depth, icon) {
                conn.clear_area(false, self.window, 0, 0, icon.width, icon.height)?;
            }
            Ok(())
        }

        #[doc(hidden)] pub fn destroy(self, conn: &XcbConn) {
            conn.destroy_window(self.window).ok();
            if let Some(cm) = self.colormap {
                conn.free_colormap(cm).ok();
            }
        }
    }

    fn upload_background_pixmap(
        conn: &XcbConn,
        window: u32,
        depth: u8,
        icon: &PreparedX11Icon,
    ) -> bool {
        let (Ok(pixmap), Ok(gc)) = (conn.generate_id(), conn.generate_id()) else {
            return false;
        };
        if conn.create_pixmap(depth, pixmap, window, icon.width, icon.height).is_err()
            || conn.create_gc(gc, pixmap, &CreateGCAux::new().graphics_exposures(0)).is_err()
        {
            conn.free_pixmap(pixmap).ok();
            return false;
        }
        let most = conn.maximum_request_bytes().saturating_sub(PUT_IMAGE_HEADER);
        let stride = usize::from(icon.width) * 4;
        let mut row_y = 0u16;
        while row_y < icon.height && stride > 0 && stride <= most {
            let rows = ((most / stride) as u16).max(1).min(icon.height - row_y);
            let start = usize::from(row_y) * stride;
            let end = start + usize::from(rows) * stride;
            if conn
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    pixmap,
                    gc,
                    icon.width,
                    rows,
                    0,
                    row_y as i16,
                    0,
                    depth,
                    &icon.bgra_premul[start..end],
                )
                .is_err()
            {
                break;
            }
            row_y += rows;
        }
        conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().background_pixmap(pixmap),
        ).ok();
        conn.free_gc(gc).ok();
        conn.free_pixmap(pixmap).ok();
        true
    }
}
