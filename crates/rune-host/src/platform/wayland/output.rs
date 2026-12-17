//! Wayland output geometry and fractional scale resolution via `wl_output` and `zxdg_output_v1`.
//!
//! winit 0.30 builds `MonitorHandle` from untransformed `wl_output.mode`, integer `wl_output.scale`,
//! and `logical_position * integer_scale`. On fractional-scale or 90/270-degree rotated outputs,
//! those values contradict `Display::native_bounds()`. Querying `wl_output` and `zxdg_output_v1`
//! in one roundtrip on a private queue recovers rotated physical dimensions, compositor logical
//! origin, and fractional scale, falling back to winit's values when `zxdg_output_manager_v1` is
//! unavailable.

use rune_core::fx::FxHashMap;

/// Rotation/reflection advertised by `wl_output.geometry`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum OutputTransform {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl OutputTransform {
    /// Whether this transform swaps width and height relative to the physical panel mode.
    #[doc(hidden)] pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Rotate90 | Self::Rotate270 | Self::Flipped90 | Self::Flipped270)
    }
}

/// Raw protocol state collected for one `wl_output` global during a single-roundtrip query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RawOutput {
    /// Active `wl_output.mode` width and height in physical hardware pixels, before `transform`.
    pub mode: Option<(i32, i32)>,
    /// `wl_output.geometry` transform.
    pub transform: OutputTransform,
    /// `wl_output.geometry` position, used if `zxdg_output_v1.logical_position` is absent.
    pub geometry_position: Option<(i32, i32)>,
    /// `wl_output.scale` integer factor (v2+); protocol default is 1 when omitted.
    pub integer_scale: Option<i32>,
    /// `zxdg_output_v1.logical_position` in global compositor logical coordinates.
    pub logical_position: Option<(i32, i32)>,
    /// `zxdg_output_v1.logical_size` in global compositor logical coordinates.
    pub logical_size: Option<(i32, i32)>,
}

/// Display geometry resolved for `crate::Display` on Wayland.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct ResolvedOutput {
    /// Origin in global compositor logical coordinates.
    pub position: (i32, i32),
    /// Physical pixel dimensions after applying `wl_output.transform`.
    pub size: (u32, u32),
    /// Effective display scale (fractional when `zxdg_output_v1.logical_size` scales the mode).
    pub scale: f64,
}

/// Resolves `Display` position, transformed physical size, and effective scale from queried
/// Wayland output metadata, falling back to winit's values when `raw` (or individual fields)
/// are absent.
#[doc(hidden)] pub fn resolve(raw: Option<&RawOutput>, fallback: ResolvedOutput) -> ResolvedOutput {
    let Some(raw) = raw else {
        return fallback;
    };
    let fallback_scale = if fallback.scale > 0.0 && fallback.scale.is_finite() {
        fallback.scale
    } else {
        1.0
    };
    let integer_scale = raw
        .integer_scale
        .filter(|&s| s > 0)
        .map(f64::from)
        .unwrap_or(fallback_scale);

    let size = match raw.mode {
        Some((w, h)) if w > 0 && h > 0 => {
            let (w, h) = (w as u32, h as u32);
            if raw.transform.swaps_axes() { (h, w) } else { (w, h) }
        }
        _ => fallback.size,
    };

    let position = raw
        .logical_position
        .or(raw.geometry_position)
        .unwrap_or(fallback.position);

    let scale = match raw.logical_size {
        Some((lw, lh)) if lw > 0 && lh > 0 && size.0 > 0 && size.1 > 0 => {
            let (lw, lh) = (lw as u32, lh as u32);
            let max_physical = size.0.max(size.1);
            let min_physical = size.0.min(size.1);
            let max_logical = lw.max(lh);
            let min_logical = lw.min(lh);
            // Compositors running in physical layout mode (for example Mutter without
            // `scale-monitor-framebuffer`) advertise `logical_size == physical_size` alongside
            // an integer `wl_output.scale > 1`; prefer `wl_output.scale` so HiDPI outputs do
            // not collapse to 1.0 (matching Chromium Ozone Wayland).
            if max_physical == max_logical && min_physical == min_logical && integer_scale > 1.0 {
                integer_scale
            } else {
                // Using the longer axis matches Chromium Ozone Wayland: it keeps scale invariant
                // across 90/270-degree rotations and minimizes rounding error from integer
                // `zxdg_output_v1.logical_size`.
                f64::from(max_physical) / f64::from(max_logical)
            }
        }
        _ => integer_scale,
    };

    ResolvedOutput { position, size, scale }
}

/// Pure protocol state tracker for long-lived `wl_output` and `zxdg_output_v1` watches.
///
/// Staged updates from `wl_output` and `zxdg_output_v1` are promoted into `committed` only when
/// atomic `done` boundaries arrive (and, when `zxdg_output_manager_v1` is present, once
/// `zxdg_output_v1` has delivered initial metadata), so callers never observe half-applied
/// scale, mode, rotation, or position updates.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Default)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct OutputTracker {
    #[doc(hidden)] pub has_xdg_manager: bool,
    #[doc(hidden)] pub entries: FxHashMap<u32, TrackedRaw>,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct TrackedRaw {
    version: u32,
    #[doc(hidden)] pub staged: RawOutput,
    #[doc(hidden)] pub committed: Option<RawOutput>,
    wl_done: bool,
    xdg_seen: bool,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
impl OutputTracker {
    #[doc(hidden)] pub fn new(has_xdg_manager: bool) -> Self {
        Self { has_xdg_manager, entries: FxHashMap::default() }
    }

    #[doc(hidden)] pub fn set_has_xdg_manager(&mut self, has_xdg_manager: bool) {
        self.has_xdg_manager = has_xdg_manager;
        if !has_xdg_manager {
            for entry in self.entries.values_mut() {
                entry.xdg_seen = true;
                entry.try_commit();
            }
        }
    }

    #[doc(hidden)] pub fn add_output(&mut self, name: u32, version: u32) {
        self.entries.insert(
            name,
            TrackedRaw {
                version,
                staged: RawOutput::default(),
                committed: None,
                wl_done: version < 2,
                xdg_seen: !self.has_xdg_manager,
            },
        );
    }

    #[doc(hidden)] pub fn remove_output(&mut self, name: u32) -> bool {
        self.entries.remove(&name).is_some()
    }

    #[doc(hidden)] pub fn on_geometry(&mut self, name: u32, pos: (i32, i32), transform: OutputTransform) {
        if let Some(entry) = self.entries.get_mut(&name) {
            entry.staged.geometry_position = Some(pos);
            entry.staged.transform = transform;
            if entry.version < 2 {
                entry.try_commit();
            }
        }
    }

    #[doc(hidden)] pub fn on_mode(&mut self, name: u32, width: i32, height: i32) {
        if let Some(entry) = self.entries.get_mut(&name) {
            entry.staged.mode = Some((width, height));
            if entry.version < 2 {
                entry.try_commit();
            }
        }
    }

    #[doc(hidden)] pub fn on_scale(&mut self, name: u32, factor: i32) {
        if let Some(entry) = self.entries.get_mut(&name) {
            entry.staged.integer_scale = Some(factor);
        }
    }

    #[doc(hidden)] pub fn on_wl_done(&mut self, name: u32) {
        if let Some(entry) = self.entries.get_mut(&name) {
            entry.wl_done = true;
            entry.try_commit();
        }
    }

    #[doc(hidden)] pub fn on_xdg_position(&mut self, name: u32, pos: (i32, i32)) {
        if let Some(entry) = self.entries.get_mut(&name) {
            entry.staged.logical_position = Some(pos);
            entry.xdg_seen = true;
        }
    }

    #[doc(hidden)] pub fn on_xdg_size(&mut self, name: u32, size: (i32, i32)) {
        if let Some(entry) = self.entries.get_mut(&name) {
            entry.staged.logical_size = Some(size);
            entry.xdg_seen = true;
        }
    }

    #[doc(hidden)] pub fn on_xdg_done(&mut self, name: u32) {
        if let Some(entry) = self.entries.get_mut(&name) {
            entry.xdg_seen = true;
            entry.try_commit();
        }
    }

    /// After an initial startup roundtrip, commits any tracked output that already received
    /// `wl_output.done` even if the compositor omitted `zxdg_output_v1` events.
    #[doc(hidden)] pub fn finish_initial_roundtrip(&mut self) {
        for entry in self.entries.values_mut() {
            if entry.wl_done {
                entry.xdg_seen = true;
                entry.try_commit();
            }
        }
    }

    #[doc(hidden)] pub fn committed(&self, name: u32) -> Option<&RawOutput> {
        self.entries.get(&name).and_then(|e| e.committed.as_ref())
    }
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
impl TrackedRaw {
    fn try_commit(&mut self) {
        if self.wl_done && self.xdg_seen {
            self.committed = Some(self.staged);
        }
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wayland {
    use super::{FxHashMap, OutputTransform, RawOutput};
    use winit::platform::wayland as rw_wayland;

    fn map_transform(discriminant: u8) -> OutputTransform {
        match discriminant {
            0 => OutputTransform::Normal,
            1 => OutputTransform::Rotate90,
            2 => OutputTransform::Rotate180,
            3 => OutputTransform::Rotate270,
            4 => OutputTransform::Flipped,
            5 => OutputTransform::Flipped90,
            6 => OutputTransform::Flipped180,
            7 => OutputTransform::Flipped270,
            _ => OutputTransform::Normal,
        }
    }

    fn snapshot_to_raw(snap: rw_wayland::WaylandOutputSnapshot) -> RawOutput {
        RawOutput {
            mode: (snap.physical_size.0 > 0 && snap.physical_size.1 > 0)
                .then_some(snap.physical_size),
            transform: map_transform(snap.transform),
            geometry_position: Some(snap.physical_position),
            integer_scale: (snap.scale_factor > 0).then_some(snap.scale_factor),
            logical_position: snap.logical_position,
            logical_size: snap.logical_size,
        }
    }

    /// Reads live `wl_output` / `zxdg_output_v1` metadata directly from `rune-window`'s
    /// `WaylandState` with zero foreign connections and zero blocking roundtrips.
    #[doc(hidden)] pub fn query(display_ptr: usize) -> FxHashMap<u32, RawOutput> {
        let Some(snapshots) = rw_wayland::query_outputs(display_ptr) else {
            return FxHashMap::default();
        };
        let mut out = FxHashMap::with_capacity_and_hasher(snapshots.len(), Default::default());
        for snap in snapshots {
            out.insert(snap.global_name, snapshot_to_raw(snap));
        }
        out
    }

    /// Zero-queue Wayland output watcher backed by `rune-window`'s live `outputs_generation`
    /// counter (never opens a foreign `EventQueue` and never arms `wake_on_wayland_read`).
    #[doc(hidden)] pub struct OutputWatch {
        display_ptr: usize,
        last_generation: u64,
    }

    impl OutputWatch {
        #[doc(hidden)] pub fn new(display_ptr: usize) -> Option<Self> {
            let generation = rw_wayland::outputs_generation(display_ptr)?;
            Some(Self { display_ptr, last_generation: generation })
        }

        /// Returns whether `rune-window`'s output generation changed since the previous check,
        /// updating the tracked generation when it did.
        #[doc(hidden)] pub fn take_changed(&mut self) -> bool {
            let Some(generation) = rw_wayland::outputs_generation(self.display_ptr) else {
                return false;
            };
            if generation != self.last_generation {
                self.last_generation = generation;
                true
            } else {
                false
            }
        }

        /// Returns the latest live `RawOutput` map from `rune-window`'s `WaylandState`.
        #[doc(hidden)] pub fn committed_map(&self) -> FxHashMap<u32, RawOutput> {
            query(self.display_ptr)
        }
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use wayland::{OutputWatch, query};
