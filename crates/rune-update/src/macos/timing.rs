//! Microsecond milestone timing (`apply-timing.json`) and append-only diagnostic logging
//! (`apply.log`) for the macOS `--apply-update` supervisor.

#![forbid(unsafe_code)]

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;

use rune_core::time::{Instant, now};

use crate::apply::MacosApplyArgs;

use super::warm::{WarmDone, now_realtime_us};

pub(super) struct Timing {
    updates: PathBuf,
    pid: u32,
    wait_pid: u32,
    version: String,
    relaunch: bool,
    pub(super) started_mono: Instant,
    entered_us: u64,
    click_epoch_us: Option<u64>,
    verify_quick_us: Option<u64>,
    pub(super) swapped_via: Option<&'static str>,
    pub(super) launched_via: Option<&'static str>,
    marks: Vec<(&'static str, u64, u64)>,
}

impl Timing {
    pub(super) fn new(a: &MacosApplyArgs) -> Self {
        let mut t = Self {
            updates: a.updates.clone(),
            pid: std::process::id(),
            wait_pid: a.wait,
            version: a.version.clone(),
            relaunch: a.relaunch,
            started_mono: now(),
            entered_us: now_realtime_us(),
            click_epoch_us: crate::apply::click_epoch_us_from_env(),
            verify_quick_us: crate::apply::verify_quick_us_from_env(),
            swapped_via: None,
            launched_via: None,
            marks: Vec::with_capacity(14),
        };
        t.marks.push(("helper.entered", t.entered_us, 0));
        t
    }

    pub(super) fn mark(&mut self, name: &'static str) {
        let wall_us = now_realtime_us();
        let delta_us = self.started_mono.elapsed().as_micros() as u64;
        self.marks.push((name, wall_us, delta_us));
    }

    pub(super) fn log(&self, line: &str) {
        std::fs::create_dir_all(&self.updates).ok();
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.updates.join("apply.log"))
        {
            writeln!(
                f,
                "[pid {}] {line} [+{} us]",
                self.pid,
                self.started_mono.elapsed().as_micros()
            )
            .ok();
        }
    }

    pub(super) fn collect_warm(&mut self, warm_done: Option<&WarmDone>) {
        let Some(slot) = warm_done else { return };
        let Ok(mut guard) = slot.try_lock() else {
            return;
        };
        if let Some((wall_us, delta_us, bytes, files)) = guard.take() {
            self.marks.push(("helper.warm_done", wall_us, delta_us));
            self.log(&format!(
                "prefetched {bytes} bytes across {files} files (done at +{delta_us} us)"
            ));
        }
    }

    pub(super) fn flush_json(&self, ok: bool, error: Option<&str>) {
        std::fs::create_dir_all(&self.updates).ok();
        let extra = crate::json::TimingExtra {
            click_epoch_us: self.click_epoch_us,
            verify_quick_us: self.verify_quick_us,
            full_hashes: Some(0),
            apply_done_epoch_us: Some(now_realtime_us()),
            ..crate::json::TimingExtra::default()
        };
        let Ok(bytes) = crate::json::encode_timing_json_pretty_with(
            self.pid,
            self.wait_pid,
            &self.version,
            self.relaunch,
            ok,
            error,
            self.swapped_via,
            self.launched_via,
            self.entered_us,
            &self.marks,
            &extra,
        ) else {
            return;
        };
        let tmp = self.updates.join(format!("apply-timing.tmp-{}", self.pid));
        if std::fs::write(&tmp, &bytes).is_ok()
            && std::fs::rename(&tmp, self.updates.join("apply-timing.json")).is_err()
        {
            std::fs::remove_file(&tmp).ok();
        }
    }
}
