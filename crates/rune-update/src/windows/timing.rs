//! Microsecond milestone timing (`apply-timing.json`) and SHA-256 invocation counting for the
//! Windows `--apply-update` supervisor.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rune_core::time::{Instant, now};

use crate::apply::{WindowsApplyArgs, elapsed_us_since, now_epoch_us};
use crate::crypto::{DigestHasher, DigestProvider};
use crate::json::{TimingExtra, encode_timing_json_pretty_with};
use crate::model::UpdateError;

use super::supervisor::{EXIT_WAIT_MS, SupervisorConfig};
use super::txf::Mode;

/// Transparent [`DigestProvider`] wrapper counting SHA-256 invocations during a Windows swap.
pub(super) struct CountingDigest<'a> {
    inner: &'a dyn DigestProvider,
    sha256_calls: AtomicU32,
}

impl<'a> CountingDigest<'a> {
    pub(super) fn new(inner: &'a dyn DigestProvider) -> Self {
        Self {
            inner,
            sha256_calls: AtomicU32::new(0),
        }
    }

    pub(super) fn sha256_calls(&self) -> u32 {
        self.sha256_calls.load(Ordering::Acquire)
    }
}

impl DigestProvider for CountingDigest<'_> {
    fn sha256(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        let hasher = self.inner.sha256()?;
        self.sha256_calls.fetch_add(1, Ordering::AcqRel);
        Ok(hasher)
    }

    fn sha512(&self) -> Result<Box<dyn DigestHasher>, UpdateError> {
        self.inner.sha512()
    }
}

pub(super) const fn tx_mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Transacted => "transacted",
        Mode::Plain => "plain-fallback",
        Mode::InPlace => "in-place",
    }
}

pub(super) struct WindowsTiming {
    updates: PathBuf,
    pid: u32,
    wait_pid: u32,
    version: String,
    relaunch: bool,
    started_mono: Instant,
    entered_us: u64,
    click_epoch_us: Option<u64>,
    verify_quick_us: Option<u64>,
    full_dll_hashes: u32,
    pub(super) tx_mode: Option<&'static str>,
    pub(super) swapped_via: Option<&'static str>,
    pub(super) launched_via: Option<&'static str>,
    helper_age_us: u64,
    pub(super) pre_wait_us: Option<u64>,
    pub(super) warm_us: Option<u64>,
    pub(super) lock_us: Option<u64>,
    pub(super) exit_wait_us: Option<u64>,
    pub(super) identify_staged_us: Option<u64>,
    pub(super) identify_prior_us: Option<u64>,
    pub(super) place_us: Option<u64>,
    pub(super) spawn_us: Option<u64>,
    pub(super) ready_wait_us: Option<u64>,
    pub(super) ready_source: String,
    marks: Vec<(&'static str, u64, u64)>,
}

impl WindowsTiming {
    pub(super) fn new(
        args: &WindowsApplyArgs,
        helper_age_us: u64,
        click_epoch_us: Option<u64>,
        verify_quick_us: Option<u64>,
    ) -> Self {
        let entered_us = now_epoch_us();
        let mut marks = Vec::with_capacity(12);
        marks.push(("helper.entered", entered_us, 0));
        Self {
            updates: args.updates.clone(),
            pid: std::process::id(),
            wait_pid: args.wait,
            version: args.version.clone(),
            relaunch: args.relaunch,
            started_mono: now(),
            entered_us,
            click_epoch_us,
            verify_quick_us,
            full_dll_hashes: 0,
            tx_mode: None,
            swapped_via: None,
            launched_via: None,
            helper_age_us,
            pre_wait_us: None,
            warm_us: None,
            lock_us: None,
            exit_wait_us: None,
            identify_staged_us: None,
            identify_prior_us: None,
            place_us: None,
            spawn_us: None,
            ready_wait_us: None,
            ready_source: "unknown".to_owned(),
            marks,
        }
    }

    pub(super) fn elapsed_us(&self) -> u64 {
        elapsed_us_since(self.started_mono)
    }

    pub(super) fn mark(&mut self, name: &'static str) {
        let wall_us = now_epoch_us();
        let delta_us = elapsed_us_since(self.started_mono);
        self.marks.push((name, wall_us, delta_us));
    }

    /// Attributes companion-DLL SHA-256 hashes from a [`super::bundle::identify_with`] /
    /// [`super::bundle::matches_id_with`] span (each hashes the `.exe` first and the companion
    /// `.dll` second, so a pair of calls indicates one companion-DLL hash).
    pub(super) fn record_dll_hashes(&mut self, before: u32, after: u32, has_dll: bool) {
        if has_dll {
            self.full_dll_hashes = self
                .full_dll_hashes
                .saturating_add(after.saturating_sub(before) / 2);
        }
    }

    /// Best-effort atomic write of `<updates>/apply-timing.json`; never fails the update.
    pub(super) fn flush_json(&self, ok: bool, error: Option<&str>, full_hashes: u32) {
        let extra = TimingExtra {
            click_epoch_us: self.click_epoch_us,
            verify_quick_us: self.verify_quick_us,
            full_hashes: Some(full_hashes),
            full_dll_hashes: Some(self.full_dll_hashes),
            tx_mode: self.tx_mode,
            helper_age_us: Some(self.helper_age_us),
            exit_wait_us: self.exit_wait_us,
            identify_staged_us: self.identify_staged_us,
            identify_prior_us: self.identify_prior_us,
            place_us: self.place_us,
            spawn_us: self.spawn_us,
            ready_wait_us: self.ready_wait_us,
            ready_source: Some(self.ready_source.as_str()),
            apply_done_epoch_us: Some(now_epoch_us()),
            pre_wait_us: self.pre_wait_us,
            warm_us: self.warm_us,
            lock_us: self.lock_us,
        };
        let Ok(bytes) = encode_timing_json_pretty_with(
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
        rune_core::fs::write_atomic_nosync(&self.updates.join("apply-timing.json"), &bytes).ok();
    }
}

pub(super) fn resolve_exit_wait_ms(cfg: &SupervisorConfig) -> u32 {
    if let Some(ms) = cfg.exit_wait_ms {
        return ms;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(plan) = crate::fault::current_plan() {
        return u32::try_from(plan.timeouts.exit_wait_ms).unwrap_or(EXIT_WAIT_MS);
    }
    EXIT_WAIT_MS
}

pub(super) fn resolve_ready_timeout(cfg: &SupervisorConfig, default: Duration) -> Duration {
    if let Some(explicit) = cfg.ready_timeout {
        return explicit;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(plan) = crate::fault::current_plan() {
        return Duration::from_millis(plan.timeouts.first_frame_ms);
    }
    default
}

#[cfg(test)]
mod tests {
    use super::WindowsTiming;
    use crate::apply::WindowsApplyArgs;

    #[test]
    fn windows_timing_serializes_optional_breakdown_fields_with_existing_keys() {
        let sb = std::env::temp_dir().join(format!("rune-update-timing-{}", std::process::id()));
        std::fs::remove_dir_all(&sb).ok();
        std::fs::create_dir_all(&sb).unwrap();
        let args = WindowsApplyArgs {
            wait: 42,
            version: "2.1.0".to_owned(),
            updates: sb.clone(),
            relaunch: true,
            ..WindowsApplyArgs::default()
        };
        let mut timing = WindowsTiming::new(&args, 500, None, None);
        timing.pre_wait_us = Some(90);
        timing.warm_us = Some(30);
        timing.lock_us = Some(40);
        timing.exit_wait_us = Some(7);
        timing.ready_wait_us = Some(120);
        timing.flush_json(true, None, 0);

        let raw = std::fs::read_to_string(sb.join("apply-timing.json")).unwrap();
        let parsed = rune_json::parse_owned(&raw).unwrap();
        assert_eq!(parsed["wait_pid"].as_u64(), Some(42));
        assert_eq!(parsed["version"].as_str(), Some("2.1.0"));
        assert_eq!(parsed["ok"].as_bool(), Some(true));
        assert_eq!(parsed["helper_age_us"].as_u64(), Some(500));
        assert_eq!(parsed["exit_wait_us"].as_u64(), Some(7));
        assert_eq!(parsed["ready_wait_us"].as_u64(), Some(120));
        assert_eq!(parsed["pre_wait_us"].as_u64(), Some(90));
        assert_eq!(parsed["warm_us"].as_u64(), Some(30));
        assert_eq!(parsed["lock_us"].as_u64(), Some(40));
        assert_eq!(parsed["marks_delta_us"]["helper.entered"].as_u64(), Some(0));

        std::fs::remove_dir_all(&sb).ok();
    }
}
