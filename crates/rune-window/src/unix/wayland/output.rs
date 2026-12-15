//! Wayland `wl_output` monitor tracking and deduplicated monitor-list helpers.

use wayland_client::protocol::wl_output::{self, Mode, WlOutput};
use wayland_client::{Connection, Dispatch, QueueHandle};

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeInfo};

use super::state::WaylandState;

/// User data attached to each bound `WlOutput` proxy.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutputData {
    pub(crate) global_name: u32,
}

/// Live Wayland output state tracked per bound `wl_output` global.
#[derive(Debug, Clone)]
pub(crate) struct OutputInfo {
    pub(crate) global_name: u32,
    pub(crate) wl_output: WlOutput,
    pub(crate) name: Option<String>,
    pub(crate) position: PhysicalPosition<i32>,
    pub(crate) size: PhysicalSize<u32>,
    pub(crate) scale_factor: i32,
    pub(crate) refresh_rate_millihertz: Option<u32>,
    pub(crate) video_modes: Vec<VideoModeInfo>,
}

impl OutputInfo {
    pub(crate) fn new(global_name: u32, wl_output: WlOutput) -> Self {
        Self {
            global_name,
            wl_output,
            name: None,
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(0, 0),
            scale_factor: 1,
            refresh_rate_millihertz: None,
            video_modes: Vec::new(),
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
        let entry = match monitors
            .iter_mut()
            .find(|m| m.wl_output == *proxy || m.global_name == data.global_name)
        {
            Some(entry) => entry,
            None => {
                monitors.push(OutputInfo::new(data.global_name, proxy.clone()));
                monitors.last_mut().unwrap()
            }
        };

        match event {
            wl_output::Event::Geometry { x, y, make, model, .. } => {
                entry.position = PhysicalPosition::new(x, y);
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
                if let wayland_client::WEnum::Value(mode_flags) = flags {
                    if mode_flags.contains(Mode::Current) {
                        entry.size = PhysicalSize::new(w, h);
                        entry.refresh_rate_millihertz = (refresh_mhz > 0).then_some(refresh_mhz);
                    }
                }
            }
            wl_output::Event::Scale { factor } => {
                entry.scale_factor = factor.max(1);
            }
            wl_output::Event::Name { name } => {
                if !name.is_empty() {
                    entry.name = Some(name);
                }
            }
            wl_output::Event::Done => {
                let snapshot = entry.clone();
                upsert_monitor(&mut monitors, snapshot, same_output);
                drop(monitors);
                // Wake `AboutToWait` in case `wl_surface.enter` arrived before `wl_output.done`.
                state.dispatched_events = true;
            }
            _ => {}
        }
    }
}