//! Wayland `wl_output` and `zxdg_output_v1` monitor tracking with atomic staged/committed snapshots.

use std::sync::atomic::Ordering;

use rune_core::linux_wayland::protocol::wl_output::{self, Mode, Transform, WlOutput};
use rune_core::linux_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use rune_core::linux_wayland::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::{
    self, ZxdgOutputManagerV1,
};
use rune_core::linux_wayland::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeInfo};
use crate::platform::wayland::WaylandOutputSnapshot;

use super::state::WaylandState;

/// User data attached to each bound `WlOutput` and `ZxdgOutputV1` proxy.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutputData {
    pub(crate) global_name: u32,
}

/// Maps `wl_output::Transform` to its protocol discriminant (`0..=7`).
#[inline]
fn transform_to_u8(transform: WEnum<Transform>) -> u8 {
    match transform {
        WEnum::Value(Transform::Normal) => 0,
        WEnum::Value(Transform::_90) => 1,
        WEnum::Value(Transform::_180) => 2,
        WEnum::Value(Transform::_270) => 3,
        WEnum::Value(Transform::Flipped) => 4,
        WEnum::Value(Transform::Flipped90) => 5,
        WEnum::Value(Transform::Flipped180) => 6,
        WEnum::Value(Transform::Flipped270) => 7,
        _ => 0,
    }
}

/// Pure double-buffered staging state for one `wl_output` / `zxdg_output_v1` pair.
///
/// Incoming `geometry`, `mode`, `scale`, `logical_position`, and `logical_size` events mutate
/// only `staged`. `committed` is updated atomically only on the protocol commit boundary
/// (`wl_output::done` / `zxdg_output_v1::done`, or immediately on `wl_output` v1 where `done` is
/// never sent), so readers never observe half-applied updates when another output commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputSnapshotState {
    global_name: u32,
    wl_version: u32,
    has_xdg_output: bool,
    wl_done_seen: bool,
    xdg_seen: bool,
    staged: WaylandOutputSnapshot,
    committed: Option<WaylandOutputSnapshot>,
}

impl OutputSnapshotState {
    pub(crate) fn new(global_name: u32, wl_version: u32, has_xdg_output: bool) -> Self {
        Self {
            global_name,
            wl_version,
            has_xdg_output,
            wl_done_seen: false,
            xdg_seen: false,
            staged: WaylandOutputSnapshot {
                global_name,
                physical_position: (0, 0),
                physical_size: (0, 0),
                logical_position: None,
                logical_size: None,
                scale_factor: 1,
                transform: 0,
                refresh_millihertz: 0,
            },
            committed: None,
        }
    }

    pub(crate) fn set_has_xdg_output(&mut self, has_xdg_output: bool) -> bool {
        self.has_xdg_output = has_xdg_output;
        if !has_xdg_output {
            self.staged.logical_position = None;
            self.staged.logical_size = None;
            self.xdg_seen = false;
            if self.wl_version < 2 || self.wl_done_seen {
                return self.publish();
            }
        }
        false
    }

    pub(crate) fn on_geometry(&mut self, x: i32, y: i32, transform: u8) -> bool {
        self.staged.physical_position = (x, y);
        self.staged.transform = transform;
        self.maybe_publish_v1()
    }

    pub(crate) fn on_current_mode(&mut self, width: i32, height: i32, refresh_millihertz: i32) -> bool {
        self.staged.physical_size = (width, height);
        self.staged.refresh_millihertz = refresh_millihertz;
        self.maybe_publish_v1()
    }

    pub(crate) fn on_scale(&mut self, factor: i32) -> bool {
        self.staged.scale_factor = factor.max(1);
        self.maybe_publish_v1()
    }

    pub(crate) fn on_logical_position(&mut self, x: i32, y: i32) {
        self.staged.logical_position = Some((x, y));
        self.xdg_seen = true;
    }

    pub(crate) fn on_logical_size(&mut self, width: i32, height: i32) {
        self.staged.logical_size = Some((width, height));
        self.xdg_seen = true;
    }

    /// Handles `zxdg_output_v1::done` (sent on xdg-output v1/v2; deprecated in v3).
    pub(crate) fn on_xdg_done(&mut self) -> bool {
        self.xdg_seen = true;
        if self.wl_version < 2 || self.wl_done_seen {
            self.publish()
        } else {
            false
        }
    }

    /// Handles `wl_output::done` (v2+ atomic commit boundary, also terminating xdg-output v3).
    pub(crate) fn on_wl_done(&mut self) -> bool {
        self.wl_done_seen = true;
        if !self.has_xdg_output || self.xdg_seen {
            self.publish()
        } else {
            false
        }
    }

    pub(crate) fn committed(&self) -> Option<WaylandOutputSnapshot> {
        self.committed
    }

    fn maybe_publish_v1(&mut self) -> bool {
        if self.wl_version < 2 && !self.has_xdg_output {
            self.publish()
        } else {
            false
        }
    }

    fn publish(&mut self) -> bool {
        self.staged.global_name = self.global_name;
        self.committed = Some(self.staged);
        true
    }
}

/// Live Wayland output state tracked per bound `wl_output` global.
#[derive(Debug, Clone)]
pub(crate) struct OutputInfo {
    pub(crate) global_name: u32,
    pub(crate) wl_output: WlOutput,
    pub(crate) xdg_output: Option<ZxdgOutputV1>,
    pub(crate) name: Option<String>,
    pub(crate) position: PhysicalPosition<i32>,
    pub(crate) size: PhysicalSize<u32>,
    pub(crate) scale_factor: i32,
    pub(crate) committed_scale_factor: i32,
    pub(crate) refresh_rate_millihertz: Option<u32>,
    pub(crate) video_modes: Vec<VideoModeInfo>,
    pub(crate) snapshot: OutputSnapshotState,
}

impl OutputInfo {
    pub(crate) fn new(global_name: u32, wl_output: WlOutput, xdg_output: Option<ZxdgOutputV1>) -> Self {
        let wl_version = wl_output.version();
        let has_xdg = xdg_output.is_some();
        Self {
            global_name,
            wl_output,
            xdg_output,
            name: None,
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(0, 0),
            scale_factor: 1,
            committed_scale_factor: 1,
            refresh_rate_millihertz: None,
            video_modes: Vec::new(),
            snapshot: OutputSnapshotState::new(global_name, wl_version, has_xdg),
        }
    }

    pub(crate) fn to_monitor_handle(&self) -> MonitorHandle {
        MonitorHandle::new(MonitorInfo {
            name: self.name.clone(),
            size: self.size,
            position: self.position,
            scale_factor: f64::from(self.scale_factor.max(1)),
            refresh_rate_millihertz: self.refresh_rate_millihertz,
            native_id: MonitorNativeId::Wayland(self.global_name),
            video_modes: self.video_modes.clone(),
        })
    }

    /// Returns the last atomically committed snapshot (never exposing staged partial updates).
    pub(crate) fn committed_snapshot(&self) -> Option<WaylandOutputSnapshot> {
        self.snapshot.committed()
    }
}

/// Compares two [`OutputInfo`] entries by proxy identity first and global `wl_output` name second.
#[inline]
pub(crate) fn same_output(a: &OutputInfo, b: &OutputInfo) -> bool {
    a.wl_output == b.wl_output || a.global_name == b.global_name
}

/// Inserts `item` into `monitors` or replaces its first match in place, removing any extra
/// duplicates so `monitors` never holds duplicate entries for one `wl_output`.
pub(crate) fn upsert_monitor<T>(
    monitors: &mut Vec<T>,
    item: T,
    mut same: impl FnMut(&T, &T) -> bool,
) {
    if let Some(pos) = monitors.iter().position(|existing| same(existing, &item)) {
        monitors[pos] = item;
        let mut idx = pos + 1;
        while idx < monitors.len() {
            if same(&monitors[idx], &monitors[pos]) {
                monitors.remove(idx);
            } else {
                idx += 1;
            }
        }
    } else {
        monitors.push(item);
    }
}

/// Removes every entry in `monitors` matching `removed`, returning whether any entry was removed.
pub(crate) fn remove_monitor<T>(
    monitors: &mut Vec<T>,
    removed: &T,
    mut same: impl FnMut(&T, &T) -> bool,
) -> bool {
    let before = monitors.len();
    monitors.retain(|existing| !same(existing, removed));
    monitors.len() != before
}

impl Dispatch<ZxdgOutputManagerV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZxdgOutputManagerV1,
        _event: zxdg_output_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputV1, OutputData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        data: &OutputData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let mut monitors = state.monitors.lock().unwrap();
        let Some(entry) = monitors.iter_mut().find(|m| m.global_name == data.global_name) else {
            return;
        };
        let committed = match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                entry.snapshot.on_logical_position(x, y);
                false
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                entry.snapshot.on_logical_size(width, height);
                false
            }
            zxdg_output_v1::Event::Done => entry.snapshot.on_xdg_done(),
            _ => false,
        };
        drop(monitors);
        if committed {
            state.outputs_generation.fetch_add(1, Ordering::Release);
            state.dispatched_events = true;
        }
    }
}

impl Dispatch<WlOutput, OutputData> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wl_output::Event,
        data: &OutputData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let mut monitors = state.monitors.lock().unwrap();
        let Some(entry) = monitors
            .iter_mut()
            .find(|m| m.wl_output == *proxy || m.global_name == data.global_name)
        else {
            return;
        };

        let mut committed = false;
        let mut wake = false;
        let mut resync_scale = false;
        match event {
            wl_output::Event::Geometry { x, y, transform, make, model, .. } => {
                entry.position = PhysicalPosition::new(x, y);
                committed = entry.snapshot.on_geometry(x, y, transform_to_u8(transform));
                if entry.name.is_none() && (!make.is_empty() || !model.is_empty()) {
                    entry.name = Some(format!("{make} {model}").trim().to_owned());
                }
            }
            wl_output::Event::Mode { flags, width, height, refresh } => {
                let w = width.max(0) as u32;
                let h = height.max(0) as u32;
                let refresh_mhz = refresh.max(0) as u32;
                let mode = VideoModeInfo {
                    size: PhysicalSize::new(w, h),
                    bit_depth: 32,
                    refresh_rate_millihertz: refresh_mhz,
                };
                if !entry.video_modes.contains(&mode) {
                    entry.video_modes.push(mode);
                }
                let is_current = match flags {
                    WEnum::Value(mode_flags) => mode_flags.contains(Mode::Current),
                    WEnum::Unknown(raw) => (raw & Mode::Current.bits()) != 0,
                };
                if is_current {
                    entry.size = PhysicalSize::new(w, h);
                    entry.refresh_rate_millihertz = (refresh_mhz > 0).then_some(refresh_mhz);
                    committed = entry.snapshot.on_current_mode(width, height, refresh.max(0));
                }
            }
            wl_output::Event::Scale { factor } => {
                entry.scale_factor = factor.max(1);
                committed = entry.snapshot.on_scale(factor);
                if proxy.version() < 2 {
                    entry.committed_scale_factor = entry.scale_factor;
                    resync_scale = true;
                }
            }
            wl_output::Event::Name { name } => {
                if !name.is_empty() {
                    entry.name = Some(name);
                }
            }
            wl_output::Event::Done => {
                entry.committed_scale_factor = entry.scale_factor;
                committed = entry.snapshot.on_wl_done();
                let snapshot = entry.clone();
                upsert_monitor(&mut monitors, snapshot, same_output);
                wake = true;
                resync_scale = true;
            }
            _ => {}
        }
        drop(monitors);
        if committed {
            state.outputs_generation.fetch_add(1, Ordering::Release);
            state.dispatched_events = true;
        } else if wake {
            // Wake `AboutToWait` in case `wl_surface.enter` arrived before `wl_output.done`.
            state.dispatched_events = true;
        }
        if resync_scale {
            state.resync_entered_output_scales();
        }
    }
}