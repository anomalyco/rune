//! Web (`wasm32-unknown-unknown`, `web-audio`) live microphone PCM capture via
//! `navigator.mediaDevices.getUserMedia` / `enumerateDevices` and `AudioWorkletNode`.
//!
//! Uses `js_sys::Reflect` and an inline `Blob` module URL (mirroring `recorder::web`) so no
//! unstable or extra `web-sys` features are required. Pure-Rust error mapping, device parsing,
//! and channel-mixing linear resampling live outside `mod dom` so native tests exercise them
//! without a browser.

use super::super::MAX_CHANNELS;
use super::devices::normalize_input_devices;
use super::{AudioInputDevice, AudioInputError, DEFAULT_INPUT_CHANNELS, DEFAULT_INPUT_SAMPLE_RATE};

/// Processor name registered inside the inline `AudioWorklet` module scope.
pub(super) const WORKLET_PROCESSOR_NAME: &str = "rune-audio-input-capture";

/// Maximum unacknowledged render-quantum buffers allowed in flight across the `AudioWorkletNode`
/// `MessagePort` before the worklet drops incoming frames.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const MAX_IN_FLIGHT: usize = 16;

/// Timeout (milliseconds) while awaiting `AudioContext.resume()` during startup.
pub(super) const RESUME_TIMEOUT_MS: i32 = 3_000;

/// Self-contained `AudioWorkletProcessor` script loaded into each stream's `AudioContext` via a
/// `blob:` URL. Interleaves incoming planar float channels into a bounded, recycled pool of
/// transferable `Float32Array` buffers (`MAX_IN_FLIGHT = 16`), dropping frames while zero credits
/// remain, replenishing credits/buffers on `"ack"` (or `{ type: "ack", buf }`), and terminating
/// cleanly when posted `"stop"`.
pub(super) const WORKLET_PROCESSOR_JS: &str = r#"class RuneAudioInputProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this._stopped = false;
    this._maxInFlight = 16;
    this._credits = 16;
    this._pool = [];
    this._dropped = 0;
    this.port.onmessage = (e) => {
      const d = e && e.data;
      if (d === "stop") {
        this._stopped = true;
        this._pool.length = 0;
        return;
      }
      if (d === "ack" || (d && d.type === "ack")) {
        if (this._credits < this._maxInFlight) this._credits++;
        const buf = d && d.buf;
        if (buf && buf.byteLength > 0 && this._pool.length < this._maxInFlight) {
          this._pool.push(buf);
        }
      }
    };
  }
  process(inputs) {
    if (this._stopped) return false;
    const input = inputs && inputs[0];
    if (!input || input.length === 0) return true;
    const ch = input.length;
    const first = input[0];
    const frames = first ? first.length : 0;
    if (frames === 0) return true;
    if (this._credits === 0) {
      this._dropped += frames;
      return true;
    }
    const need = frames * ch;
    let pcm = null;
    while (this._pool.length > 0) {
      const buf = this._pool.pop();
      if (buf && buf.byteLength === need * 4) {
        pcm = new Float32Array(buf);
        break;
      }
    }
    if (!pcm) pcm = new Float32Array(need);
    if (ch === 1) {
      pcm.set(first);
    } else {
      for (let f = 0; f < frames; f++) {
        const base = f * ch;
        for (let c = 0; c < ch; c++) {
          const plane = input[c];
          pcm[base + c] = plane ? plane[f] : 0;
        }
      }
    }
    const dropped = this._dropped;
    this._dropped = 0;
    this._credits--;
    this.port.postMessage({ ch, pcm, dropped }, [pcm.buffer]);
    return true;
  }
}
registerProcessor("rune-audio-input-capture", RuneAudioInputProcessor);
"#;

/// Settlement state for racing `AudioContext.resume()` against startup timeout or cancellation.
/// The first event wins; later events are ignored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ResumeState {
    #[default]
    Pending,
    Resolved,
    Rejected,
    TimedOut,
    Cancelled,
    ScheduleFailed,
}

impl ResumeState {
    pub(super) fn settle(&mut self, next: Self) -> bool {
        if *self != Self::Pending || next == Self::Pending {
            return false;
        }
        *self = next;
        true
    }

    pub(super) const fn needs_teardown(self) -> bool {
        matches!(
            self,
            Self::Rejected | Self::TimedOut | Self::Cancelled | Self::ScheduleFailed
        )
    }

    #[cfg(test)]
    pub(super) const fn should_clear_timer(self) -> bool {
        !matches!(self, Self::Pending | Self::ScheduleFailed)
    }
}

/// One-shot acknowledgment guard guaranteeing every received worklet packet posts at most one ack
/// (explicitly via [`Self::send`], or via `on_drop` when dropped on an early return or unwind).
pub(super) struct AckGuard<P, F: FnOnce(P)> {
    port: Option<P>,
    on_drop: Option<F>,
}

impl<P, F: FnOnce(P)> AckGuard<P, F> {
    pub(super) fn new(port: Option<P>, on_drop: F) -> Self {
        Self {
            port,
            on_drop: Some(on_drop),
        }
    }

    pub(super) fn send(mut self, f: impl FnOnce(P)) {
        self.on_drop = None;
        if let Some(port) = self.port.take() {
            f(port);
        }
    }
}

impl<P, F: FnOnce(P)> Drop for AckGuard<P, F> {
    fn drop(&mut self) {
        if let (Some(port), Some(on_drop)) = (self.port.take(), self.on_drop.take()) {
            on_drop(port);
        }
    }
}

/// Converts worklet-dropped input frames into output-rate, output-channel-aligned sample counts
/// using saturating `u128` arithmetic rounded to the nearest whole output frame when
/// `in_rate > 0 && in_rate != out_rate` (matching `SampleRing`'s frame-aligned drop accounting).
pub(super) const fn dropped_output_samples(
    dropped_in_frames: u64,
    in_rate: u32,
    out_rate: u32,
    out_channels: u16,
) -> u64 {
    let out_frames = if in_rate > 0 && in_rate != out_rate {
        let num = (dropped_in_frames as u128)
            .saturating_mul(out_rate as u128)
            .saturating_add((in_rate as u128) / 2);
        let scaled = num / (in_rate as u128);
        if scaled > u64::MAX as u128 {
            u64::MAX
        } else {
            scaled as u64
        }
    } else {
        dropped_in_frames
    };
    out_frames.saturating_mul(out_channels as u64)
}

/// Maps a browser `DOMException` / JS error `(name, message)` thrown during `stage`
/// (`"getUserMedia"`, `"enumerateDevices"`, `"addModule"`, `"resume"`, etc.) into a typed
/// [`AudioInputError`].
pub(super) fn classify_web_input_error(name: &str, message: &str, stage: &str) -> AudioInputError {
    let detail = message.trim();
    let fmt_msg = |base: &str| {
        if detail.is_empty() {
            base.to_owned()
        } else {
            format!("{base}: {detail}")
        }
    };
    match name.trim() {
        "NotAllowedError" | "PermissionDeniedError" => {
            AudioInputError::PermissionDenied(fmt_msg("microphone access is denied"))
        }
        "SecurityError" => {
            if stage == "addModule" {
                AudioInputError::OpenFailed(fmt_msg(
                    "couldn't load AudioWorklet module (blocked by Content-Security-Policy; allow blob: in worker-src/script-src)",
                ))
            } else {
                AudioInputError::PermissionDenied(fmt_msg(
                    "microphone capture requires a secure context (HTTPS)",
                ))
            }
        }
        "NotFoundError" | "DevicesNotFoundError" | "OverconstrainedError" => {
            AudioInputError::DeviceNotFound(fmt_msg("no matching microphone is connected"))
        }
        "NotReadableError" | "TrackStartError" => {
            AudioInputError::OpenFailed(fmt_msg("the microphone is in use by another app"))
        }
        "TimeoutError" => {
            if stage == "resume" {
                AudioInputError::OpenFailed(fmt_msg(
                    "AudioContext.resume timed out (a user gesture may be required)",
                ))
            } else {
                AudioInputError::OpenFailed(fmt_msg("web audio input timed out"))
            }
        }
        "AbortError" => {
            if stage == "addModule" {
                AudioInputError::OpenFailed(fmt_msg(
                    "couldn't load AudioWorklet module (blocked by Content-Security-Policy or aborted)",
                ))
            } else {
                AudioInputError::OpenFailed(fmt_msg("microphone startup was interrupted"))
            }
        }
        _ => {
            if stage == "addModule" {
                AudioInputError::OpenFailed(fmt_msg(
                    "couldn't load AudioWorklet module (ensure AudioWorklet and blob: module URLs are allowed by CSP)",
                ))
            } else {
                AudioInputError::OpenFailed(fmt_msg("couldn't open web audio input"))
            }
        }
    }
}

/// Filters raw `(kind, device_id, label)` records returned by `enumerateDevices()` down to
/// normalized `audioinput` descriptors sorted with `"default"` first.
pub(super) fn parse_web_input_devices(
    raw: impl IntoIterator<Item = (String, String, String)>,
) -> Vec<AudioInputDevice> {
    let devices = raw
        .into_iter()
        .filter(|(kind, _, _)| kind.trim() == "audioinput")
        .map(|(_, id, label)| {
            let is_default = id.trim() == "default";
            AudioInputDevice::new(
                id,
                label,
                is_default,
                DEFAULT_INPUT_CHANNELS,
                DEFAULT_INPUT_SAMPLE_RATE,
            )
        })
        .collect();
    normalize_input_devices(devices)
}

#[inline]
fn clean_sample(s: f32) -> f32 {
    if s.is_finite() { s } else { 0.0 }
}

/// Stateful streaming channel-mixer and linear resampler adapting interleaved `AudioWorklet`
/// chunks from `in_rate` Hz to `out_rate` Hz and `out_channels` interleaved channels while
/// reusing internal scratch buffers across callbacks.
pub(super) struct PcmConverter {
    in_rate: u32,
    out_rate: u32,
    out_channels: usize,
    prev: [f32; MAX_CHANNELS as usize],
    has_prev: bool,
    pos: f64,
    mixed: Vec<f32>,
    out: Vec<f32>,
}

impl PcmConverter {
    pub(super) fn new(in_rate: u32, out_rate: u32, out_channels: u16) -> Self {
        Self {
            in_rate: in_rate.max(1),
            out_rate: out_rate.max(1),
            out_channels: usize::from(out_channels).clamp(1, usize::from(MAX_CHANNELS)),
            prev: [0.0; MAX_CHANNELS as usize],
            has_prev: false,
            pos: 0.0,
            mixed: Vec::new(),
            out: Vec::new(),
        }
    }

    /// Converts an interleaved `f32` chunk with `in_channels` channels into interleaved `f32`
    /// frames matching `(out_rate, out_channels)`.
    pub(super) fn convert(&mut self, input: &[f32], in_channels: usize) -> &[f32] {
        self.out.clear();
        if in_channels == 0 {
            return &self.out;
        }
        let frames = input.len() / in_channels;
        if frames == 0 {
            return &self.out;
        }
        let out_ch = self.out_channels;

        // Fast path when sample rate matches: remix channels straight into `out`.
        if self.in_rate == self.out_rate {
            self.out.resize(frames * out_ch, 0.0);
            Self::remix(
                &input[..frames * in_channels],
                in_channels,
                out_ch,
                &mut self.out,
            );
            return &self.out;
        }

        // Remix channels at the input rate into `mixed`, then linearly resample into `out`.
        self.mixed.resize(frames * out_ch, 0.0);
        Self::remix(
            &input[..frames * in_channels],
            in_channels,
            out_ch,
            &mut self.mixed,
        );

        let step = f64::from(self.in_rate) / f64::from(self.out_rate);
        let est_frames = ((frames as f64) / step).ceil() as usize + 2;
        self.out.reserve(est_frames.saturating_mul(out_ch));
        let last_idx = (frames - 1) as f64;
        while self.pos <= last_idx {
            if self.pos < 0.0 && self.has_prev {
                let t = (self.pos + 1.0).clamp(0.0, 1.0) as f32;
                for c in 0..out_ch {
                    let a = self.prev[c];
                    let b = self.mixed[c];
                    self.out.push(a + (b - a) * t);
                }
            } else {
                let clamped = self.pos.max(0.0);
                let i0 = (clamped as usize).min(frames - 1);
                let i1 = (i0 + 1).min(frames - 1);
                let t = (clamped - i0 as f64) as f32;
                let base0 = i0 * out_ch;
                let base1 = i1 * out_ch;
                for c in 0..out_ch {
                    let a = self.mixed[base0 + c];
                    let b = self.mixed[base1 + c];
                    self.out.push(a + (b - a) * t);
                }
            }
            self.pos += step;
        }
        let last_base = (frames - 1) * out_ch;
        self.prev[..out_ch].copy_from_slice(&self.mixed[last_base..last_base + out_ch]);
        self.has_prev = true;
        self.pos -= frames as f64;
        &self.out
    }

    fn remix(src: &[f32], in_ch: usize, out_ch: usize, dst: &mut [f32]) {
        let frames = src.len() / in_ch;
        if in_ch == out_ch {
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                *d = clean_sample(s);
            }
            return;
        }
        if out_ch == 1 {
            let inv = 1.0 / (in_ch as f32);
            for f in 0..frames {
                let base = f * in_ch;
                let mut sum = 0.0f32;
                for c in 0..in_ch {
                    sum += clean_sample(src[base + c]);
                }
                dst[f] = sum * inv;
            }
            return;
        }
        if in_ch == 1 {
            for f in 0..frames {
                let v = clean_sample(src[f]);
                let base = f * out_ch;
                for c in 0..out_ch {
                    dst[base + c] = v;
                }
            }
            return;
        }
        let copy_ch = in_ch.min(out_ch);
        for f in 0..frames {
            let sbase = f * in_ch;
            let dbase = f * out_ch;
            for c in 0..copy_ch {
                dst[dbase + c] = clean_sample(src[sbase + c]);
            }
            for c in copy_ch..out_ch {
                dst[dbase + c] = 0.0;
            }
        }
    }
}

// ============================================================================
// Browser `AudioWorklet` backend (`wasm32-unknown-unknown` + `web-audio`)

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
mod dom;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
mod resume;

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
pub(super) use dom::{
    PlatformHandle, list_devices, list_devices_async, open_stream, open_stream_async,
};
