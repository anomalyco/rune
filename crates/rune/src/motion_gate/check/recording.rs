//! A run's recording: each element's presented state per frame, sampled from the element tree.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ElementInfo;

use super::{
    BUTTON, EXITING, GROWING, Handover, INK, LIVE, Paint, SCROLLING, ScrollSample, TEXT, VIRTUAL, area,
    painted, raster,
};

#[derive(Clone, Copy, Debug)]
pub struct Snap {
    pub rect: [f32; 4],
    pub vis: [f32; 4],
    /// Tight laid-out ink bounds for text leaves, clipped to `vis`, when present.
    pub text_rect: Option<[f32; 4]>,
    pub op: f32,
    pub scale: f32,
    pub flags: u8,
    /// A loop's phase (0 to 1); NaN without one.
    pub phase: f32,
    /// How far scrolling carries it, x and y ([`ElementInfo::scrolled`]).
    pub scrolled: [f32; 2],
    /// Sticky shift in points ([`ElementInfo::stuck`]).
    pub stuck: f32,
}

pub struct Track {
    pub path: String,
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
}

#[derive(Default)]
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
    /// Per frame: the box (x y w h, points) of the tooltip Rune drew for `El::help`, which
    /// shows and hides at once after a rest, as AppKit's does.
    pub tips: Vec<Option<[f32; 4]>>,
    /// `El::matched` handovers recorded during the run.
    pub handovers: Vec<Handover>,
    /// Per frame: vertical scroll viewport snapshots.
    pub scroll_tracks: Vec<Vec<ScrollSample>>,
    /// Per frame: wall/CPU frame time in milliseconds (for `CellMetrics::hitch_ms_per_s`).
    pub frame_cpu_ms: Vec<f32>,
    /// App-supplied invariant failures `(first_frame, element, detail, extra_frames)`.
    pub(super) invariants: Vec<(usize, String, String, usize)>,
}

impl Recording {
    pub fn new(size: (f32, f32), hz: f64) -> Self {
        Recording { size, hz, ..Default::default() }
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

    /// Records the scroll viewport snapshots for the frame just sampled.
    pub fn scroll_samples(&mut self, samples: Vec<ScrollSample>) {
        self.scroll_tracks.resize_with(self.frames.saturating_sub(1), Vec::new);
        self.scroll_tracks.push(samples);
    }

    pub(super) fn track(&mut self, path: &str, parent: Option<usize>) -> usize {
        if let Some(&i) = self.index.get(path) {
            return i;
        }
        let i = self.tracks.len();
        self.tracks.push(Track { path: path.to_owned(), parent, role: "group", frames: Vec::new(), text: None, words: Vec::new(), edits: Vec::new(), paint: Vec::new() });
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
        self.sample_with(els, None);
    }

    /// Takes one frame of the element tree and what each element painted, by path and whether
    /// it's leaving (`Runtime::paints`).
    pub(crate) fn sample_with(&mut self, els: &[ElementInfo], paints: Option<&crate::runtime::HashMap<(String, bool), Paint>>) {
        let k = self.frames;
        self.frames += 1;
        // An element exiting beside a live one at the same path (a key re-added mid-exit) is
        // its own track.
        let live: HashSet<&str> = els.iter().filter(|e| !e.exiting).map(|e| e.path.as_str()).collect();
        let mut ids = vec![usize::MAX; els.len()];
        // Children follow their parent, so one pass from the end carries ink up the tree.
        let mut ink = vec![false; els.len()];
        let mut parent_of = vec![false; els.len()];
        for e in els {
            if let Some(p) = e.parent.filter(|&p| p < els.len()) { parent_of[p] = true; }
        }
        for (i, e) in els.iter().enumerate().rev() {
            let paints = e.fill.a > 0.01 || e.text.as_deref().is_some_and(|t| !t.is_empty()) || !parent_of[i];
            ink[i] |= paints && e.opacity > 0.02;
            if ink[i] && let Some(p) = e.parent.filter(|&p| p < els.len()) { ink[p] = true; }
        }
        for (i, e) in els.iter().enumerate() {
            let path = if e.exiting && live.contains(e.path.as_str()) { [e.path.as_str(), " (leaving)"].concat() } else { e.path.clone() };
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
            let track = &mut self.tracks[t];
            if track.frames.last().is_some_and(|f| f.0 == k) {
                continue; // a duplicate path this frame: keep the first
            }
            track.parent = parent.or(track.parent);
            track.role = e.role;
            if track.text.is_none() { track.text = e.text.clone().filter(|t| !t.is_empty()); }
            // A field's words change as they're typed (a link's words are its own).
            if let Some(words) = e.text.as_deref().filter(|t| !t.is_empty() && (!e.focusable || e.role == "link"))
                && track.words.last().is_none_or(|w| w.1 != words)
            {
                track.words.push((k, words.to_owned()));
            }
            if e.focusable && e.role != "link" {
                let words = e.text.as_deref().unwrap_or("");
                if track.edits.last().map_or(!words.is_empty(), |w| w.1 != words) { track.edits.push((k, words.to_owned())); }
            }
            let text_rect = e.text_size.and_then(|[tw, th]| {
                if tw <= 0.0 || th <= 0.0 { return None; }
                let iw = (e.rect[2] - e.inset[0] - e.inset[2]).max(0.0);
                let ih = (e.rect[3] - e.inset[1] - e.inset[3]).max(0.0);
                let raw = [e.rect[0] + e.inset[0], e.rect[1] + e.inset[1], tw.min(iw), th.min(ih)];
                let clipped = painted::meet(&raw, &e.visible);
                (area(&clipped) > 0.0).then_some(clipped)
            });
            track.frames.push((k, Snap { rect: e.rect, vis: e.visible, text_rect, op: e.opacity, scale: e.scale, flags, phase: e.loop_phase.map_or(f32::NAN, |p| p as f32), scrolled: e.scrolled, stuck: e.stuck }));
            if let Some(paints) = paints {
                track.paint.resize(track.frames.len() - 1, None);
                track.paint.push(paints.get(&(e.path.clone(), e.exiting)).cloned());
            }
        }
    }
}
