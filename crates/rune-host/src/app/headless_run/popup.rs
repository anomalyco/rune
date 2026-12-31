//! Thread-local bridge connecting `rune-shell`'s simulated `PopupHost` to headless runtimes and
//! `rune-devtools`'s `--snap` compositor without coupling those two crates.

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

#[cfg(not(target_arch = "wasm32"))]
rune_core::tls::thread_local! {
    pub(super) static HEADLESS_POPUP_VIEWPORT: std::cell::Cell<Option<(f32, f32, f32)>> = const { std::cell::Cell::new(None) };
    static HEADLESS_POPUP_CAPTURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static HEADLESS_POPUP_SNAPSHOTS: std::cell::RefCell<Vec<HeadlessPopupSnapshot>> = const { std::cell::RefCell::new(Vec::new()) };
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

/// Scopes simulated-popup snapshot capture and viewport state for a single headless run.
#[must_use = "hold the guard for the duration of the headless snapshot run"]
#[doc(hidden)] pub struct HeadlessPopupCaptureGuard {
    #[cfg(not(target_arch = "wasm32"))]
    prev_capture: bool,
    #[cfg(not(target_arch = "wasm32"))]
    prev_viewport: Option<(f32, f32, f32)>,
    #[cfg(not(target_arch = "wasm32"))]
    prev_snapshots: Vec<HeadlessPopupSnapshot>,
}

impl HeadlessPopupCaptureGuard {
    #[doc(hidden)] pub fn enter(capture: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                prev_capture: HEADLESS_POPUP_CAPTURE.with(|slot| slot.replace(capture)),
                prev_viewport: HEADLESS_POPUP_VIEWPORT.with(|slot| slot.replace(None)),
                prev_snapshots: HEADLESS_POPUP_SNAPSHOTS
                    .with(|slot| std::mem::take(&mut *slot.borrow_mut())),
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
        {
            HEADLESS_POPUP_CAPTURE.with(|slot| slot.set(self.prev_capture));
            HEADLESS_POPUP_VIEWPORT.with(|slot| slot.set(self.prev_viewport));
            let prev = std::mem::take(&mut self.prev_snapshots);
            HEADLESS_POPUP_SNAPSHOTS.with(|slot| *slot.borrow_mut() = prev);
        }
    }
}

/// True when the current thread is executing a headless run that wants simulated popup pixels
/// (such as `--snap`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn headless_popup_capture_enabled() -> bool {
    HEADLESS_POPUP_CAPTURE.with(std::cell::Cell::get)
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

/// Removes a single dismissed simulated popup's snapshot.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn remove_headless_popup_snapshot(host_id: u64, popup_id: u64) {
    HEADLESS_POPUP_SNAPSHOTS.with(|slot| {
        slot.borrow_mut()
            .retain(|s| !(s.host_id == host_id && s.popup_id == popup_id));
    });
}

/// Removes all snapshots owned by `host_id` on shutdown or drop.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn remove_headless_popup_host(host_id: u64) {
    HEADLESS_POPUP_SNAPSHOTS.with(|slot| {
        slot.borrow_mut().retain(|s| s.host_id != host_id);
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
