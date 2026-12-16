//! Validate flag combinations and resolve the runtime settings they select.

use super::Args;
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
use super::Length;
use crate::runtime::RuntimeCore;

impl Args {
    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.plan.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            return Err("--plan needs a non-empty file path or - for stdin");
        }
        if self.plan.is_some() && (self.playground.is_some() || self.variant.is_some()) {
            return Err("--plan specifies story and variant per shot; drop --playground and --variant");
        }
        #[cfg(feature = "hot")]
        let plan_hot_conflict = self.snap_on_patch.is_some() || self.hot_control.is_some();
        #[cfg(not(feature = "hot"))]
        let plan_hot_conflict = false;
        if self.plan.is_some()
            && (self.snap.is_some() || self.video.is_some() || self.out.is_some() || self.strip.is_some()
                || self.tree.is_some() || self.trace.is_some() || self.html.is_some() || self.desktop.is_some()
                || self.script.is_some() || self.clip_out.is_some() || self.list_scenes || self.list_stories.is_some()
                || self.list_windows || self.first_pixels || self.frames.is_some() || self.duration.is_some()
                || self.until_idle.is_some() || self.max_duration.is_some() || self.at_mark.is_some() || self.start_mark.is_some()
                || self.native || self.realtime || self.inspect_socket.is_some() || self.shutter.is_some()
                || self.video_codec.is_some() || self.prores.is_some() || self.crf.is_some() || self.bitrate.is_some()
                || plan_hot_conflict)
        {
            return Err("--plan cannot be combined with single-run capture, script, or listing flags");
        }
        if self.plan.is_some() && self.at.is_some_and(|t| !t.is_finite() || t < 0.0) {
            return Err("--at must be finite and non-negative");
        }
        if self.plan.is_some() && self.theme.as_deref().is_some_and(|t| !matches!(t, "dark" | "light")) {
            return Err("--theme is dark or light");
        }
        if self.variant.is_some() && self.playground.is_none() { return Err("--variant needs --playground"); }
        if self.stage.is_some() && self.playground.is_none() && self.plan.is_none() { return Err("--stage needs --playground"); }
        if self.stage.is_some() && self.size.is_some() { return Err("--stage conflicts with --size"); }
        if self.stage.is_some_and(|(w, h)| !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0) {
            return Err("--stage must be finite and above zero");
        }
        if self.text_scale.is_some_and(|v| !v.is_finite() || v <= 0.0) {
            return Err("--text-scale must be finite and above zero");
        }
        let pixels = self.snap.is_some() || self.video.is_some() || self.out.is_some() || self.strip.is_some() || self.plan.is_some();
        let frame_range = self.frames.is_some() || self.duration.is_some() || self.until_idle.is_some() || self.max_duration.is_some();
        let crop_target = pixels || frame_range;
        if self.crop_key.is_some() && !crop_target { return Err("--crop KEY needs --snap, --video, --out, --strip or a frame range"); }
        if self.whole_window && !crop_target { return Err("--whole-window needs --snap, --video, --out, --strip or a frame range"); }
        if self.stage_only && (self.playground.is_none() || !crop_target) { return Err("--stage-only needs --playground and pixel output"); }
        if self.stage_only && self.whole_window { return Err("--stage-only conflicts with --whole-window"); }
        if !self.fps.is_finite() || self.fps <= 0.0 { return Err("--fps must be finite and above zero"); }
        if self.shutter.is_some_and(|s| s.validate().is_err()) { return Err("--shutter expects N or N:ANGLE (samples in 1..=64, angle in (0, 360])"); }
        if self.video_fps.is_some_and(|v| !v.is_finite() || v <= 0.0) { return Err("--video-fps must be finite and above zero"); }
        if (self.seekable || self.video_fps.is_some()) && self.video.is_none() { return Err("--seekable and --video-fps need --video"); }
        if (self.video_codec.is_some() || self.prores.is_some() || self.crf.is_some() || self.bitrate.is_some()) && self.video.is_none() { return Err("--codec, --prores, --crf and --bitrate need --video"); }
        if self.crf.is_some() && self.bitrate.is_some() { return Err("--crf cannot be combined with --bitrate"); }
        if self.video_codec.is_some() && self.prores.is_some() { return Err("--codec cannot be combined with --prores"); }
        if self.until_idle.is_some_and(|v| !v.is_finite() || v < 0.0) { return Err("--until-idle must be finite and non-negative"); }
        if self.max_duration.is_some_and(|v| !v.is_finite() || v <= 0.0) { return Err("--max-duration must be finite and above zero"); }
        if self.native && (self.until_idle.is_some() || self.max_duration.is_some() || self.clip_out.is_some() || self.shutter.is_some()) { return Err("clip capture and shutter flags require a headless run"); }
        if self.desktop.is_some() && (self.crop_key.is_some() || self.stage_only || self.until_idle.is_some() || self.clip_out.is_some() || self.list_stories.is_some() || self.shutter.is_some()) { return Err("keyed crop, idle stop, clip metadata, shutter and story listing require a single-window capture; drop --desktop"); }
        let settle_target = pixels || self.tree.is_some() || self.frames.is_some();
        if self.settle && !settle_target { return Err("--settle needs --snap, --tree, --video, --out, --strip or --frames"); }
        if !self.tree_at.is_empty() && self.tree.is_none() { return Err("--tree-at needs --tree"); }
        if self.cpu_boot.is_some() && self.snap.is_none() { return Err("--cpu-boot needs --snap"); }
        if self.window_script.is_some() && self.headless() { return Err("--window-script replays in a real window: it does not combine with a headless run (--script, --snap, --tree, ...)"); }
        if self.inspect_background && self.inspect_socket.is_none() { return Err("--inspect-background requires --inspect-socket"); }
        if self.inspect_socket.as_ref().is_some_and(|p| p.as_os_str().is_empty()) { return Err("--inspect-socket needs a non-empty socket path"); }
        if self.inspect_socket.is_some() {
            #[cfg(feature = "hot")]
            let inspect_hot_conflict = self.snap_on_patch.is_some() || self.hot_control.is_some();
            #[cfg(not(feature = "hot"))]
            let inspect_hot_conflict = false;
            if self.realtime && self.native {
                return Err("--inspect-socket cannot combine --realtime with --native");
            }
            if self.duration == Some(Length::Auto) {
                return Err("--inspect-socket with --duration requires a numeric duration in seconds, not auto");
            }
            if let Some(Length::Seconds(d)) = self.duration
                && (!d.is_finite() || d <= 0.0)
            {
                return Err("--duration with --inspect-socket must be finite and above zero");
            }
            if self.desktop.is_some() {
                return Err("--inspect-socket cannot combine with --desktop backdrop capture (use --realtime --inspect-socket for multi-window headless inspect with cross-window input)");
            }
            if self.snap.is_some()
                || self.plan.is_some()
                || self.tree.is_some()
                || self.html.is_some()
                || (!self.native && (self.script.is_some() || self.trace.is_some() || self.frames.is_some() || self.out.is_some()))
                || self.video.is_some()
                || self.strip.is_some()
                || self.list_scenes
                || self.list_stories.is_some()
                || self.until_idle.is_some()
                || self.clip_out.is_some()
                || self.first_pixels
                || self.list_windows
                || self.shutter.is_some()
                || inspect_hot_conflict
            {
                return Err("--inspect-socket cannot combine with one-shot capture, script, export, or listing flags (use --realtime, --duration, or --max-duration for headless mode)");
            }
        }
        Ok(())
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn apply_accessibility_preferences(&self, rt: &mut RuntimeCore) {
        self.prefer.apply_to(rt);
        if let Some(scale) = self.text_scale {
            rt.set_system_text_scale(scale);
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn apply_accessibility_preferences_with(&self, fallback: &Args, rt: &mut RuntimeCore) {
        self.prefer.merge(fallback.prefer).apply_to(rt);
        if let Some(scale) = self.text_scale.or(fallback.text_scale) {
            rt.set_system_text_scale(scale);
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn video_rate(&self) -> f64 { self.video_fps.unwrap_or(self.fps) }

    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn capture_crop_requested(&self) -> bool { self.crop_key.is_some() || self.stage_only }

    /// Whether `--inspect-socket` runs against an offscreen GPU headless host rather than a live
    /// OS window.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn headless_inspect_socket(&self) -> bool {
        self.inspect_socket.is_some() && self.headless()
    }

    pub fn headless(&self) -> bool {
        #[cfg(feature = "hot")]
        if self.snap_on_patch.is_some() { return true; }
        self.snap.is_some()
            || self.plan.is_some()
            || self.tree.is_some()
            || self.html.is_some()
            || (!self.native
                && (self.script.is_some() || self.trace.is_some() || self.frames.is_some() || self.duration.is_some() || self.out.is_some()))
            || self.video.is_some()
            || self.strip.is_some()
            || self.list_scenes
            || self.list_stories.is_some()
            || self.until_idle.is_some()
            || self.max_duration.is_some()
            || self.clip_out.is_some()
            || self.first_pixels
            || self.list_windows
            || self.desktop.is_some()
            || (self.inspect_socket.is_some() && self.realtime && !self.native)
    }
}

/// Whether this process runs headless: its arguments ask for an offscreen render, a scripted
/// run, a trace or a listing rather than a window, as `Args::headless` decides. Parsed from the
/// process's arguments once, so it answers before `run` (to skip a tray, global shortcuts or
/// network work in a scripted run, say), with `--help` and a malformed flag handled as `run`
/// handles them. In a release build without Rune's `tooling` feature, process arguments are not
/// parsed and this returns `false`. An app that passes `App::args` asks
/// `Args::parse_from(..).headless()` instead.
pub fn is_headless() -> bool {
    static HEADLESS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let headless = *HEADLESS.get_or_init(|| Args::parse_process().headless());
    if headless {
        rune_core::headless::set_headless(true);
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio(true);
    }
    headless
}
