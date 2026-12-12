//! A run's recording: each element's presented state per frame (after all keep/clamp passes),
//! per-frame timing/wake metadata, preserved pre-clip/pre-unmount samples, and witness contracts.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ElementInfo;

use super::witness::WitnessSet;
use super::{
    BUTTON, EXITING, GROWING, Handover, INK, LIVE, Paint, SCROLLING, ScrollSample, TEXT, VIRTUAL,
    area, on_window, painted, raster, user_input_between,
};

/// Compact 1-byte-per-pixel sRGB luma buffer captured from `Run::pixels` RGBA frames.
#[derive(Clone, Debug, PartialEq)]
pub struct LumaFrame {
    pub w: u32,
    pub h: u32,
    pub luma: Vec<u8>,
}

/// Per-frame runtime metadata captured alongside the presented element tree.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameMeta {
    /// Monotonic frame timestamp on the runtime clock, in seconds.
    pub timestamp_s: f64,
    /// Exact display/view scale (`device_px / pt`).
    pub scale: f32,
    /// Scripted input/step label that landed on this frame, if any.
    pub script_step: Option<String>,
    /// Active animation source bitmask (`AnimSource` bits; `0` when not animating).
    pub wake_sources: u16,
    /// Concise wake/deadline owner summary (`None` when completely quiet).
    pub wake_reason: Option<String>,
    /// Next scheduled logical wake deadline on the runtime clock (`None` allows indefinite sleep).
    pub wake_deadline_s: Option<f64>,
    /// True when any arming handler wake or scheduled deadline remains pending.
    pub has_pending_wakes: bool,
    /// True when `RuntimeCore::animating` remained active after this frame.
    pub animating: bool,
    /// Raw `CommitWhy` bitmask of commits on this frame (`0` when no commit ran).
    pub commit_why: u16,
}

impl Default for FrameMeta {
    fn default() -> Self {
        Self {
            timestamp_s: 0.0,
            scale: 1.0,
            script_step: None,
            wake_sources: 0,
            wake_reason: None,
            wake_deadline_s: None,
            has_pending_wakes: false,
            animating: false,
            commit_why: 0,
        }
    }
}

/// Per-node motion trajectory, velocity, retarget epoch, and vector port metadata on one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseSample {
    /// Authored/layout target rect `[x, y, w, h]` in window points.
    pub target: [f32; 4],
    /// Per-axis velocity `[vx, vy, vw, vh]` in `pt/s`.
    pub velocity: [f32; 4],
    /// Target effective opacity (`NaN` when resting at current opacity).
    pub target_op: f32,
    /// Opacity velocity in `alpha/s`.
    pub vel_op: f32,
    /// Active spring/track identifier hash (`0` when stationary).
    pub spring_id: u32,
    /// Monotonic transition epoch incremented whenever this track's target retargets.
    pub transition_epoch: u32,
    /// Combined live/motion intent bitmask.
    pub intent: u32,
    /// Most recent frame index at which this track retargeted (`None` before first retarget).
    pub last_retarget: Option<usize>,
    /// Optional start/end port coordinates `[x0, y0, x1, y1]` in window points (for edges/arrows).
    pub endpoints: Option<[f32; 4]>,
}

impl Default for PoseSample {
    fn default() -> Self {
        Self {
            target: [0.0; 4],
            velocity: [0.0; 4],
            target_op: f32::NAN,
            vel_op: 0.0,
            spring_id: 0,
            transition_epoch: 0,
            intent: 0,
            last_retarget: None,
            endpoints: None,
        }
    }
}

/// Runtime-only per-node motion probe collected after `RuntimeCore::frame` finishes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NodeMotionProbe {
    pub ancestor_clip: [f32; 4],
    pub eff_opacity: f32,
    pub velocity: [f32; 4],
    pub target_op: f32,
    pub vel_op: f32,
    pub spring_id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snap {
    pub rect: [f32; 4],
    pub vis: [f32; 4],
    /// Tight laid-out ink bounds for text leaves, clipped to `vis`, when present.
    pub text_rect: Option<[f32; 4]>,
    /// Unclipped content/ink bounds in window points (preserved even when `vis` clips to zero).
    pub raw_ink: Option<[f32; 4]>,
    /// Actual ancestor clip intersection `[x, y, w, h]` in window points (`[NaN; 4]` when unset).
    pub clip: [f32; 4],
    pub op: f32,
    /// Effective opacity including `layer_opacity` and masks (`NaN` falls back to `op`).
    pub eff_op: f32,
    pub scale: f32,
    pub flags: u8,
    /// A loop's phase (0 to 1); NaN without one.
    pub phase: f32,
    /// How far scrolling carries it, x and y ([`ElementInfo::scrolled`]).
    pub scrolled: [f32; 2],
    /// Sticky shift in points ([`ElementInfo::stuck`]).
    pub stuck: f32,
    /// Presented draw order (`Paint::rank` or 1-based pre-order rank; `0` when unknown).
    pub draw_order: u32,
}

impl Default for Snap {
    fn default() -> Self {
        Self {
            rect: [0.0; 4],
            vis: [0.0; 4],
            text_rect: None,
            raw_ink: None,
            clip: [f32::NAN; 4],
            op: 1.0,
            eff_op: f32::NAN,
            scale: 1.0,
            flags: 0,
            phase: f32::NAN,
            scrolled: [0.0; 2],
            stuck: 0.0,
            draw_order: 0,
        }
    }
}

impl Snap {
    /// Effective presented opacity including `layer_opacity` and masks (falling back to `op`).
    #[inline]
    pub fn effective_op(&self) -> f32 {
        if self.eff_op.is_nan() { self.op } else { self.eff_op }
    }

    /// Recorded ancestor clip intersection in window points, or `[0, 0, w, h]` when unbounded/unset.
    #[inline]
    pub fn ancestor_clip(&self, window: (f32, f32)) -> [f32; 4] {
        if !self.clip[0].is_nan() {
            self.clip
        } else if area(&self.vis) > 0.0 {
            [
                self.vis[0].min(self.rect[0]),
                self.vis[1].min(self.rect[1]),
                self.vis[2].max(self.rect[2]).min(window.0),
                self.vis[3].max(self.rect[3]).min(window.1),
            ]
        } else {
            [0.0, 0.0, window.0, window.1]
        }
    }

    /// Unclipped ink bounds in window points (`raw_ink` when recorded, else `rect`).
    #[inline]
    pub fn unclipped_ink(&self) -> [f32; 4] {
        self.raw_ink.or(self.text_rect).unwrap_or(self.rect)
    }
}

#[derive(Clone, Debug)]
pub struct Track {
    pub path: String,
    /// Stable semantic identifier (`test_id`, `trace_name`, or `#N`-stripped keyed path).
    pub semantic_id: String,
    pub parent: Option<usize>,
    pub role: &'static str,
    /// Frame index → presented state, for the frames it was mounted (sorted).
    pub frames: Vec<(usize, Snap)>,
    pub text: Option<String>,
    /// Its words each time they changed, from the frame they showed.
    pub words: Vec<(usize, String)>,
    /// A field's own words each time they changed (typed, pasted, set or cleared), which
    /// `words` leaves out.
    pub edits: Vec<(usize, String)>,
    /// What it painted on each of `frames` (empty when the recording has no paint).
    pub paint: Vec<Option<Paint>>,
    /// Per-frame trajectory/velocity/epoch metadata aligned with `frames`.
    pub poses: Vec<Option<PoseSample>>,
    /// Most recent live/visible `(frame, Snap)` sample preserved across zero-clip or unmount.
    pub last_live: Option<(usize, Snap)>,
    /// Every `(loss_frame, pre_loss_live_snap)` where a previously visible track became fully
    /// clipped, zero-alpha, or unmounted.
    pub lost_samples: Vec<(usize, Snap)>,
}

impl Default for Track {
    fn default() -> Self {
        Self {
            path: String::new(),
            semantic_id: String::new(),
            parent: None,
            role: "group",
            frames: Vec::new(),
            text: None,
            words: Vec::new(),
            edits: Vec::new(),
            paint: Vec::new(),
            poses: Vec::new(),
            last_live: None,
            lost_samples: Vec::new(),
        }
    }
}

impl Track {
    pub(in crate::motion_gate) fn at(&self, k: usize) -> Option<&Snap> {
        self.frames.binary_search_by_key(&k, |f| f.0).ok().map(|i| &self.frames[i].1)
    }

    /// What it painted on frame `k`.
    pub fn paint_at(&self, k: usize) -> Option<&Paint> {
        let i = self.frames.binary_search_by_key(&k, |f| f.0).ok()?;
        self.paint.get(i)?.as_ref()
    }

    /// Motion trajectory/velocity/epoch metadata on frame `k`.
    pub fn pose_at(&self, k: usize) -> Option<&PoseSample> {
        let i = self.frames.binary_search_by_key(&k, |f| f.0).ok()?;
        self.poses.get(i)?.as_ref()
    }

    /// Last visible/live `(frame, Snap)` recorded strictly before `k`.
    pub fn last_live_before(&self, k: usize, size: (f32, f32)) -> Option<(usize, Snap)> {
        if let Some(&(lk, ls)) = self.lost_samples.iter().rfind(|(lk, _)| *lk <= k)
            && lk == k
        {
            return Some((k.saturating_sub(1), ls));
        }
        self.frames
            .iter()
            .rev()
            .find(|(fk, s)| *fk < k && seen_eff(s, size))
            .map(|&(fk, s)| (fk, s))
    }
}

#[inline]
pub(super) fn seen_eff(s: &Snap, size: (f32, f32)) -> bool {
    s.effective_op() > 0.02 && area(&on_window(&s.vis, size)) >= 1.0
}

/// Derives a stable semantic identifier from `test_id`, `trace_name`, or `#N`-stripped `path`.
pub fn semantic_id_of(
    path: &str,
    test_id: Option<&str>,
    trace_name: Option<&str>,
    key: Option<&str>,
) -> String {
    if let Some(tid) = test_id.filter(|s| !s.is_empty()) {
        return tid.to_owned();
    }
    if let Some(tn) = trace_name.filter(|s| !s.is_empty()) {
        return tn.to_owned();
    }
    let base = path.trim_end_matches(" (leaving)");
    let mut out = String::with_capacity(base.len());
    for seg in base.split('/') {
        if seg.is_empty()
            || (seg.starts_with('#') && !seg[1..].is_empty() && seg[1..].bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(seg);
    }
    if out.is_empty() {
        key.unwrap_or(base).to_owned()
    } else {
        out
    }
}

pub struct Recording {
    pub size: (f32, f32),
    pub hz: f64,
    pub tracks: Vec<Track>,
    pub(super) index: HashMap<String, usize>,
    /// Frames an input or a scripted event landed on, with what it was. One named `event…` is
    /// data arriving, not a hand on the app: it doesn't let a pinned scroll go (see `unpinned`).
    pub inputs: Vec<(usize, String)>,
    /// Frames sampled so far.
    pub frames: usize,
    /// Frames before this are the settled start: what's mounted there loaded with the view.
    pub start: usize,
    /// Frames at which the view loaded content that must arrive still (see `load-motion`).
    pub loads: Vec<usize>,
    /// Per frame: whether the runtime wanted another.
    pub awake: Vec<bool>,
    /// The frame the cell's motion ended on (see `wakes-after-end`).
    pub quiet_from: Option<usize>,
    /// Explicit semantic-work completion frame checked by `wake-after-drain`.
    pub semantic_end: Option<usize>,
    /// Required consecutive zero-wake logical ticks after `semantic_end` (default `120`).
    pub drain_ticks: usize,
    /// Optional post-setup active frame budget in milliseconds checked by `frame-deadline`.
    pub frame_budget_ms: Option<f32>,
    /// The app rolls its live numbers, so a count or a clock ticking in place ("9s" → "10s") is
    /// a `text-swap` too. By default a tick passes.
    pub counts_roll: bool,
    /// Per frame [`super::super::Run`] stepped: whether a viewport scrolled, and the app's reasons
    /// for the view to run again (`CommitWhy` bits: its `poll`, a handler, a layout read).
    pub(super) scrolled: Vec<(bool, u16)>,
    /// Per frame: a commit landed at once (`Tx::instant`), so what it changed steps by design.
    pub instant: Vec<bool>,
    /// Per frame: the composited window in cells ([`raster`]), shared while it's unchanged.
    pub grids: Vec<Option<Arc<raster::Grid>>>,
    /// Per frame: optional rendered pixel luma reference captured via `Run::pixels`.
    pub luma_frames: Vec<Option<Arc<LumaFrame>>>,
    /// Per frame: the box (x y w h, points) of the tooltip Rune drew for `El::help`, which
    /// shows and hides at once after a rest, as AppKit's does.
    pub tips: Vec<Option<[f32; 4]>>,
    /// `El::matched` handovers recorded during the run.
    pub handovers: Vec<Handover>,
    /// Per frame: vertical scroll viewport snapshots (post-keep & post-clamp).
    pub scroll_tracks: Vec<Vec<ScrollSample>>,
    /// Per frame: wall/CPU frame time in milliseconds (for `CellMetrics::hitch_ms_per_s` & `frame-deadline`).
    pub frame_cpu_ms: Vec<f32>,
    /// Per frame: monotonic timestamp, exact scale, script step, wake reason, and wake deadline.
    pub frame_meta: Vec<FrameMeta>,
    /// Opt-in witness groups, exemptions, ownership invariants, and action contracts.
    pub witnesses: WitnessSet,
    /// App-supplied invariant failures `(first_frame, element, detail, extra_frames)`.
    pub(super) invariants: Vec<(usize, String, String, usize)>,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            size: (0.0, 0.0),
            hz: 0.0,
            tracks: Vec::new(),
            index: HashMap::new(),
            inputs: Vec::new(),
            frames: 0,
            start: 0,
            loads: Vec::new(),
            awake: Vec::new(),
            quiet_from: None,
            semantic_end: None,
            drain_ticks: 120,
            frame_budget_ms: None,
            counts_roll: false,
            scrolled: Vec::new(),
            instant: Vec::new(),
            grids: Vec::new(),
            luma_frames: Vec::new(),
            tips: Vec::new(),
            handovers: Vec::new(),
            scroll_tracks: Vec::new(),
            frame_cpu_ms: Vec::new(),
            frame_meta: Vec::new(),
            witnesses: WitnessSet::default(),
            invariants: Vec::new(),
        }
    }
}

impl Recording {
    pub fn new(size: (f32, f32), hz: f64) -> Self {
        Recording { size, hz, ..Default::default() }
    }

    /// Display scale (`device_px / pt`) at frame `k` (falling back to `1.0`).
    #[inline]
    pub fn scale_at(&self, k: usize) -> f32 {
        self.frame_meta
            .get(k)
            .map(|m| m.scale)
            .filter(|&s| s.is_finite() && s > 0.0)
            .unwrap_or(1.0)
    }

    /// Frame step `Δt` in seconds ending at frame `k`.
    #[inline]
    pub fn dt_at(&self, k: usize) -> f64 {
        if k > 0
            && let (Some(a), Some(b)) = (self.frame_meta.get(k - 1), self.frame_meta.get(k))
        {
            let dt = b.timestamp_s - a.timestamp_s;
            if dt.is_finite() && dt > 1e-6 {
                return dt;
            }
        }
        if self.hz > 0.0 { 1.0 / self.hz } else { 1.0 / 60.0 }
    }

    /// Records frame metadata for the frame just sampled.
    pub fn push_frame_meta(&mut self, meta: FrameMeta) {
        self.frame_meta.resize_with(self.frames.saturating_sub(1), FrameMeta::default);
        self.frame_meta.push(meta);
    }

    /// Attaches 8-bit sRGB luma pixels from a rendered RGBA reference frame to the frame just
    /// sampled, enabling per-pixel regional seam verification (`raster-seam`).
    pub fn push_rgba_pixels(&mut self, w: u32, h: u32, rgba: &[u8]) {
        if (w as usize).saturating_mul(h as usize).saturating_mul(4) > rgba.len() {
            return;
        }
        let mut luma = Vec::with_capacity((w * h) as usize);
        for px in rgba[..(w as usize * h as usize * 4)].chunks_exact(4) {
            let y = ((77 * u32::from(px[0]) + 150 * u32::from(px[1]) + 29 * u32::from(px[2])) >> 8) as u8;
            luma.push(y);
        }
        self.luma_frames.resize(self.frames.saturating_sub(1), None);
        self.luma_frames.push(Some(Arc::new(LumaFrame { w, h, luma })));
    }

    /// Records explicit start/end port coordinates `[x0, y0, x1, y1]` (window points) on `path`
    /// at `frame` for `detached-edge` port-attachment checks.
    pub fn set_track_endpoints(&mut self, frame: usize, path: &str, endpoints: [f32; 4]) {
        let Some(ti) = self
            .index
            .get(path)
            .copied()
            .or_else(|| self.tracks.iter().position(|t| t.path == path))
        else {
            return;
        };
        let track = &mut self.tracks[ti];
        let Ok(fi) = track.frames.binary_search_by_key(&frame, |f| f.0) else { return };
        track.poses.resize(track.frames.len(), None);
        let pose = track.poses[fi].get_or_insert_with(|| PoseSample {
            target: track.frames[fi].1.rect,
            ..PoseSample::default()
        });
        pose.endpoints = Some(endpoints);
    }

    /// The frame just run: `scrolling` while a viewport moved, `why` its commits' reasons.
    pub(crate) fn commits(&mut self, scrolling: bool, why: u16) {
        use crate::runtime::CommitWhy as W;
        self.scrolled.push((scrolling, why & (W::POLL | W::INPUT | W::LAYOUT | W::READ)));
        self.instant.push(why & W::INSTANT != 0);
    }

    /// The frame just sampled's composited window.
    pub fn grid(&mut self, grid: Option<Arc<raster::Grid>>) {
        self.grids.resize(self.frames.saturating_sub(1), None);
        self.grids.push(grid);
    }

    /// Records the scroll viewport snapshots for the frame just sampled, deriving `input_delta_y`
    /// and `committed_keep_y` across consecutive frames when unset.
    pub fn scroll_samples(&mut self, mut samples: Vec<ScrollSample>) {
        let k = self.frames.saturating_sub(1);
        for s in &mut samples {
            if s.raw_offset_y == 0.0 && s.offset_y != 0.0 && s.viewport_h == 0.0 {
                s.raw_offset_y = s.offset_y;
            }
            if k > 0
                && s.input_delta_y == 0.0
                && s.committed_keep_y == 0.0
                && let Some(prev_list) = self.scroll_tracks.get(k - 1)
                && let Some(prev) = prev_list.iter().find(|p| p.path == s.path)
            {
                let d_off = s.offset_y - prev.offset_y;
                let d_max = s.max_y - prev.max_y;
                if s.user_scrolling || user_input_between(self, k, k) {
                    s.input_delta_y = d_off;
                } else if !s.pinned
                    && d_max.abs() > 0.01
                    && d_off.abs() > 0.01
                    && d_max.signum() == d_off.signum()
                {
                    s.committed_keep_y = d_off;
                }
            }
        }
        self.scroll_tracks.resize_with(self.frames.saturating_sub(1), Vec::new);
        self.scroll_tracks.push(samples);
    }

    pub(super) fn track(&mut self, path: &str, parent: Option<usize>) -> usize {
        if let Some(&i) = self.index.get(path) {
            return i;
        }
        let i = self.tracks.len();
        self.tracks.push(Track {
            path: path.to_owned(),
            semantic_id: semantic_id_of(path, None, None, None),
            parent,
            role: "group",
            ..Track::default()
        });
        self.index.insert(path.to_owned(), i);
        i
    }

    pub fn input(&mut self, what: impl Into<String>) {
        self.inputs.push((self.frames, what.into()));
    }

    /// Checks a declarative invariant on the most recently sampled frame, recording an
    /// `"invariant"` finding when `!ok` (coalescing repeated failures of the same `(element, detail)`).
    pub fn assert_invariant(&mut self, element: impl Into<String>, ok: bool, detail: impl Into<String>) {
        if ok {
            return;
        }
        let frame = self.frames.saturating_sub(1);
        let (element, detail) = (element.into(), detail.into());
        if let Some(prev) = self.invariants.iter_mut().find(|x| x.1 == element && x.2 == detail) {
            prev.3 += 1;
        } else {
            self.invariants.push((frame, element, detail, 0));
        }
    }

    /// Takes one frame of the element tree.
    pub fn sample(&mut self, els: &[ElementInfo]) {
        self.sample_presented(els, None, None);
    }

    /// Takes one frame of the element tree and what each element painted, by path and whether
    /// it's leaving (`Runtime::paints`).
    #[cfg(test)]
    pub(crate) fn sample_with(
        &mut self,
        els: &[ElementInfo],
        paints: Option<&crate::runtime::HashMap<(String, bool), Paint>>,
    ) {
        self.sample_presented(els, paints, None);
    }

    /// Samples the presented frame after all keep/clamp passes, including painted properties and
    /// runtime motion probes, and preserves the last live sample for any newly clipped or
    /// unmounted track.
    pub(crate) fn sample_presented(
        &mut self,
        els: &[ElementInfo],
        paints: Option<&crate::runtime::HashMap<(String, bool), Paint>>,
        probes: Option<&crate::runtime::HashMap<(String, bool), NodeMotionProbe>>,
    ) {
        let k = self.frames;
        self.frames += 1;
        let live: HashSet<&str> = els.iter().filter(|e| !e.exiting).map(|e| e.path.as_str()).collect();
        let mut ids = vec![usize::MAX; els.len()];
        let mut ink = vec![false; els.len()];
        let mut parent_of = vec![false; els.len()];
        for e in els {
            if let Some(p) = e.parent.filter(|&p| p < els.len()) {
                parent_of[p] = true;
            }
        }
        for (i, e) in els.iter().enumerate().rev() {
            let eff_op = e.opacity * e.layer_opacity;
            let paints_self = e.fill.a > 0.01
                || e.text.as_deref().is_some_and(|t| !t.is_empty())
                || !parent_of[i];
            ink[i] |= paints_self && eff_op > 0.02;
            if ink[i]
                && let Some(p) = e.parent.filter(|&p| p < els.len())
            {
                ink[p] = true;
            }
        }
        for (i, e) in els.iter().enumerate() {
            let path = if e.exiting && live.contains(e.path.as_str()) {
                [e.path.as_str(), " (leaving)"].concat()
            } else {
                e.path.clone()
            };
            let parent = e.parent.and_then(|p| ids.get(p).copied()).filter(|&p| p != usize::MAX);
            let t = self.track(&path, parent);
            ids[i] = t;
            let mut flags = 0;
            if e.exiting { flags |= EXITING }
            if e.scrolling { flags |= SCROLLING }
            if e.in_growing_row || e.revealing { flags |= GROWING }
            if e.live_intent != 0 { flags |= LIVE }
            if e.virtual_extent { flags |= VIRTUAL }
            if e.role == "text" { flags |= TEXT }
            if e.role == "button" { flags |= BUTTON }
            if ink[i] { flags |= INK }

            let key_lookup = (e.path.clone(), e.exiting);
            let paint_entry = paints.and_then(|m| m.get(&key_lookup));
            let probe_entry = probes.and_then(|m| m.get(&key_lookup));

            let track = &mut self.tracks[t];
            if track.frames.last().is_some_and(|f| f.0 == k) {
                continue;
            }
            track.parent = parent.or(track.parent);
            track.role = e.role;
            if e.test_id.is_some() || e.trace_name.is_some() || track.semantic_id.is_empty() {
                track.semantic_id = semantic_id_of(
                    &path,
                    e.test_id.as_deref(),
                    e.trace_name,
                    e.key.as_deref(),
                );
            }
            if track.text.is_none() {
                track.text = e.text.clone().filter(|t| !t.is_empty());
            }
            if let Some(words) = e
                .text
                .as_deref()
                .filter(|t| !t.is_empty() && (!e.focusable || e.role == "link"))
                && track.words.last().is_none_or(|w| w.1 != words)
            {
                track.words.push((k, words.to_owned()));
            }
            if e.focusable && e.role != "link" {
                let words = e.text.as_deref().unwrap_or("");
                if track.edits.last().map_or(!words.is_empty(), |w| w.1 != words) {
                    track.edits.push((k, words.to_owned()));
                }
            }
            let raw_text_ink = e.text_size.and_then(|[tw, th]| {
                if tw <= 0.0 || th <= 0.0 {
                    return None;
                }
                let iw = (e.rect[2] - e.inset[0] - e.inset[2]).max(0.0);
                let ih = (e.rect[3] - e.inset[1] - e.inset[3]).max(0.0);
                Some([e.rect[0] + e.inset[0], e.rect[1] + e.inset[1], tw.min(iw), th.min(ih)])
            });
            let text_rect = raw_text_ink.and_then(|raw| {
                let clipped = painted::meet(&raw, &e.visible);
                (area(&clipped) > 0.0).then_some(clipped)
            });
            let raw_ink = raw_text_ink.or_else(|| {
                let paints_box = paint_entry.is_some_and(Paint::paints_box) || e.fill.a > 0.01;
                (paints_box && e.rect[2] > 0.0 && e.rect[3] > 0.0).then_some(e.rect)
            });
            let eff_op = probe_entry.map_or(e.opacity * e.layer_opacity, |pr| pr.eff_opacity);
            let clip = probe_entry.map_or(e.visible, |pr| pr.ancestor_clip);
            let draw_order = paint_entry.map_or((i + 1) as u32, |p| p.rank);
            let snap = Snap {
                rect: e.rect,
                vis: e.visible,
                text_rect,
                raw_ink,
                clip,
                op: e.opacity,
                eff_op,
                scale: e.scale,
                flags,
                phase: e.loop_phase.map_or(f32::NAN, |p| p as f32),
                scrolled: e.scrolled,
                stuck: e.stuck,
                draw_order,
            };

            // Track target retargets & transition epochs continuously.
            let prev_pose = track.poses.last().and_then(|p| *p);
            let target = e.target;
            let target_op = probe_entry.map_or(f32::NAN, |pr| pr.target_op);
            let retargeted = prev_pose.is_some_and(|pp| {
                (0..4).any(|ax| (pp.target[ax] - target[ax]).abs() > 1e-3)
                    || (!pp.target_op.is_nan()
                        && !target_op.is_nan()
                        && (pp.target_op - target_op).abs() > 1e-3)
            });
            let transition_epoch = prev_pose.map_or(0, |pp| pp.transition_epoch + u32::from(retargeted));
            let last_retarget = if retargeted {
                Some(k)
            } else {
                prev_pose.and_then(|pp| pp.last_retarget)
            };
            let intent = e.live_intent | (paint_entry.map_or(0u32, |p| u32::from(p.intent)) << 16);
            let pose = PoseSample {
                target,
                velocity: probe_entry.map_or([0.0; 4], |pr| pr.velocity),
                target_op,
                vel_op: probe_entry.map_or(0.0, |pr| pr.vel_op),
                spring_id: probe_entry.map_or(0, |pr| pr.spring_id),
                transition_epoch,
                intent,
                last_retarget,
                endpoints: None,
            };

            track.frames.push((k, snap));
            if let Some(paints) = paints {
                track.paint.resize(track.frames.len() - 1, None);
                track.paint.push(paints.get(&key_lookup).cloned());
            }
            track.poses.resize(track.frames.len() - 1, None);
            track.poses.push(Some(pose));
        }

        // Preserve the last live sample for every track that just became clipped-out or unmounted.
        let size = self.size;
        for track in &mut self.tracks {
            let cur = track.at(k).copied();
            let cur_live = cur.is_some_and(|s| seen_eff(&s, size));
            if k > 0
                && !cur_live
                && let Some(prev) = track.at(k - 1).copied()
                && seen_eff(&prev, size)
            {
                track.lost_samples.push((k, prev));
            }
            if let Some(s) = cur
                && cur_live
            {
                track.last_live = Some((k, s));
            }
        }
    }
}

