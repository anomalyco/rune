//! `Tx::fly_text` and `Tx::launch` requests, and the text handoff in screen coordinates. The destination is measured after growth and scroll
//! each frame. One analytic growth-spring progress interpolates source to live destination,
//! so the copy joins the bubble without a second spring lagging behind scroll follow.

use rune_motion::{Animated, PropClass, Rect};
use crate::growth::GROWTH;
use crate::render::Instance;
use crate::Tx;

#[derive(Clone, Debug)]
#[doc(hidden)] pub struct LaunchRequest {
    pub source: String,
    pub target: String,
    pub gate: Option<crate::Live<f32>>,
    pub clearance: f32,
}

impl Tx {
    /// Fly the visible text of an existing keyed field to a newly mounted keyed text node.
    /// The runtime captures the previous presentation and measures the live destination each
    /// frame, after row growth and scroll. Either side is a key unique in the view, or a key
    /// path such as `"msg-42/body"`: the `body` text whose nearest keyed ancestor is `msg-42`,
    /// so every row can reuse the same local keys.
    pub fn fly_text(&mut self, source: impl Into<String>, destination: impl Into<String>) {
        self.cold_mut().text_flights.push((source.into(), destination.into()));
    }

    /// Launch an element that mounts in this commit from where another element's text shows,
    /// as a sent message leaves its composer. The element keyed `destination` starts with its
    /// first text on `source`'s text, at its own size, and travels one straight screen path to
    /// its place on the `tok::motion::REFLOW` spring (or the commit's [`Tx::motion`]). Until it
    /// lands it draws above the whole window and outside every clip, so it can rise out of a
    /// panel into a scroll view; the source can clear in the same commit. Keys and key paths
    /// work as in [`Tx::fly_text`]. Under Reduce Motion, or when the destination was already
    /// mounted, it does nothing.
    pub fn launch(&mut self, source: impl Into<String>, destination: impl Into<String>) {
        self.launch_rising(source, destination, 0.0);
    }

    /// Like [`Self::launch`], but rise out of the source before crossing to a moving
    /// destination. `clearance` is the rise in points to aim for while the destination
    /// scrolls into place. The same spring releases that clearance as it lands.
    /// Non-positive or non-finite clearance uses the straight path.
    pub fn launch_rising(&mut self, source: impl Into<String>, destination: impl Into<String>, clearance: f32) {
        self.cold_mut().launches.push(LaunchRequest {
            source: source.into(), target: destination.into(), gate: None, clearance,
        });
    }

    /// Like [`Self::launch`], and holds `gate` at `0.0` while this launch is waiting or airborne,
    /// releasing `gate` back to `1.0` on the exact frame the last launch sharing it lands (or
    /// misses under Reduce Motion). Lets captions such as `Pending` stay invisible while a bubble
    /// flies through their band and fade in cleanly the moment it settles — with zero timers.
    pub fn launch_gated(&mut self, source: impl Into<String>, destination: impl Into<String>, gate: crate::Live<f32>) {
        self.cold_mut().launches.push(LaunchRequest {
            source: source.into(), target: destination.into(), gate: Some(gate), clearance: 0.0,
        });
    }

    /// Like [`Self::launch_rising`] and [`Self::launch_gated`] combined: rises by `clearance`
    /// points while crossing to `destination`, and holds `gate` at `0.0` until the last launch
    /// sharing it lands (or misses under Reduce Motion). Non-positive or non-finite clearance
    /// uses the straight path.
    pub fn launch_rising_gated(
        &mut self,
        source: impl Into<String>,
        destination: impl Into<String>,
        clearance: f32,
        gate: crate::Live<f32>,
    ) {
        self.cold_mut().launches.push(LaunchRequest {
            source: source.into(), target: destination.into(), gate: Some(gate), clearance,
        });
    }

    /// The `El::matched` flights this change starts draw outside every clip until they land, as
    /// a [`Tx::launch`] does, rather than inside their destinations' clips: for elements that
    /// move between parts of the window that clip them, as tabs moving from a titlebar's strip
    /// into a sidebar that opens as they land, where a clip would hide them for most of the way.
    pub fn unclipped_flights(&mut self) {
        self.cold_mut().unclipped_flights = true;
    }
}

#[doc(hidden)] pub struct TextFlight {
    pub source_key: String,
    pub target_key: String,
    pub source: Rect,
    pub source_clip: [f32; 4],
    pub glyphs: Vec<Instance>,
    pub scale: f32,
    pub destination: Rect,
    progress: Animated<f32>,
    born: f64,
    pub presented: Rect,
    pub clip: [f32; 4],
    pub source_alpha: f32,
    pub target_alpha: f32,
    pub outline_generation: u64,
}

impl TextFlight {
    pub fn new(source_key: String, target_key: String, source: Rect, source_clip: [f32; 4], glyphs: Vec<Instance>, scale: f32, now: f64) -> Self {
        let mut progress = Animated::new(0.0).with_class(PropClass::Opacity);
        progress.animate_to(1.0, GROWTH, now);
        Self { source_key, target_key, source, source_clip, glyphs, scale,
            destination: source, progress, born: now, presented: source,
            clip: source_clip, source_alpha: 1.0, target_alpha: 0.0, outline_generation: 0 }
    }

    /// Tags this flight with the `OutlineStore::generation()` active when its glyphs were captured.
    pub fn with_outline_generation(mut self, outline_generation: u64) -> Self {
        self.outline_generation = outline_generation;
        self
    }

    pub fn progress(&self, now: f64, reduced: bool) -> f32 {
        let raw = if reduced { ((now - self.born) / 0.15) as f32 } else { self.progress.sample(now) };
        if raw.is_nan() { 0.0 } else { raw.clamp(0.0, 1.0) }
    }

    pub fn measure(&mut self, target: Rect, now: f64, reduced: bool) -> bool {
        self.destination = target;
        let p = if reduced { 1.0 } else { self.progress(now, false) };
        let from = self.source;
        self.presented = Rect::new(from.x + (target.x - from.x) * p, from.y + (target.y - from.y) * p,
            from.w + (target.w - from.w) * p, from.h + (target.h - from.h) * p);
        if reduced { self.progress(now, true) >= 1.0 } else { self.progress.is_settled(now) }
    }

    /// The node at `path` keyed `key` is this flight's source.
    pub fn departs(&self, path: &str, key: Option<&str>) -> bool {
        selects(&self.source_key, path, key)
    }

    /// The node at `path` keyed `key` is this flight's destination.
    pub fn lands(&self, path: &str, key: Option<&str>) -> bool {
        selects(&self.target_key, path, key)
    }

    pub fn alphas(&self, target: Rect, now: f64, reduced: bool) -> (f32, f32) {
        let p = self.progress(now, reduced);
        if reduced { return (1.0 - p, p); }
        let rewrap = (target.h - self.source.h).abs() > 2.0;
        let (out, end) = if rewrap { (0.25, 0.4) } else { (0.4, 0.5) };
        ((1.0 - p / out).clamp(0.0, 1.0),
            if rewrap { ((p - 0.1) / (end - 0.1)).clamp(0.0, 1.0) } else { (p / end).clamp(0.0, 1.0) })
    }
}

/// Whether `selector` names the node at `path` keyed `key`: either its key, or a key path such
/// as `msg-42/body` whose leading keys are the node's nearest keyed ancestors (unkeyed ones are
/// skipped), so repeated row-local keys can be told apart.
#[doc(hidden)] pub fn selects(selector: &str, path: &str, key: Option<&str>) -> bool {
    let Some(key) = key else { return false };
    if selector == key { return true; }
    let Some(scope) = selector.strip_suffix(key).and_then(|s| s.strip_suffix('/')) else { return false };
    let Some((above, own)) = path.rsplit_once('/') else { return false };
    crate::runtime::element_path::segment_matches_key(own, key)
        && crate::runtime::element_path::keyed_suffix_matches(above, scope)
}

/// Whether `selector` names a highlight keyed `key` in the text at `path`: [`selects`] for
/// `{path}/{key}`, without building it.
#[doc(hidden)] pub fn selects_under(selector: &str, path: &str, key: &str) -> bool {
    if selector == key { return true; }
    let Some(scope) = selector.strip_suffix(key).and_then(|s| s.strip_suffix('/')) else { return false };
    crate::runtime::element_path::keyed_suffix_matches(path, scope)
}

/// Transform glyph geometry without changing its atlas footprint. Clip edges share the same
/// transform; a soft inset handles lines that were only partly visible in the source editor.
#[doc(hidden)] pub fn transformed(mut q: Instance, from: Rect, to: Rect, scale: f32, alpha: f32, clip: [f32; 4], fade: [f32; 4]) -> Instance {
    let zoom = to.w / from.w.max(0.01);
    let map = |v: f32, from: f32, to: f32| (to + (v / scale - from) * zoom) * scale;
    if q.kind() == Some(crate::render::Kind::Glyph) && q.radii[3] > 0.0 {
        // An outline glyph (`text::Outline`) moves its pen and magnifies its pixel: crisp in flight.
        q.radii = [map(q.radii[0], from.x, to.x), map(q.radii[1], from.y, to.y), q.radii[2], q.radii[3] * zoom];
    } else {
        q.uv[2] = q.rect[2];
        q.uv[3] = q.rect[3];
    }
    q.rect = [
        (to.x + (q.rect[0] / scale - from.x) * zoom) * scale,
        (to.y + (q.rect[1] / scale - from.y) * zoom) * scale,
        q.rect[2] * zoom,
        q.rect[3] * zoom,
    ];
    q.fill = q.fill.map(|v| v * alpha);
    q.clip = clip.map(|v| v * scale);
    q.fade = crate::render::pack_fade(fade.map(|v| (v * scale).clamp(-65504.0, 65504.0)), q.clip, q.clip);
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flight() -> TextFlight {
        TextFlight::new("source".into(), "target".into(), Rect::new(40.0, 400.0, 500.0, 40.0),
            [40.0, 400.0, 540.0, 440.0], Vec::new(), 2.0, 0.0)
    }

    #[test]
    fn moving_destination_uses_shared_progress_without_restarting_it() {
        let mut f = flight();
        f.measure(Rect::new(120.0, 260.0, 400.0, 22.0), 0.0, false);
        let p = f.progress.sample(0.08);
        let v = f.progress.velocity(0.08);
        f.measure(Rect::new(120.0, 220.0, 400.0, 22.0), 0.08, false);
        assert_eq!(f.progress.sample(0.08), p);
        assert_eq!(f.progress.velocity(0.08), v);
        assert_eq!(f.presented.y, 400.0 + (220.0 - 400.0) * p);
        assert!(f.measure(Rect::new(120.0, 220.0, 400.0, 22.0), 2.0, false));
    }

    #[test]
    fn flight_is_time_based_and_reduced_motion_only_fades() {
        let target = Rect::new(120.0, 260.0, 400.0, 22.0);
        let mut slow = flight();
        let mut fast = flight();
        slow.measure(target, 0.0, false);
        fast.measure(target, 0.0, false);
        for i in 1..=30 {
            slow.measure(target, i as f64 / 30.0, false);
            for j in (i * 4 - 3)..=i * 4 { fast.measure(target, j as f64 / 120.0, false); }
            assert_eq!(slow.presented, fast.presented);
        }
        let mut f = flight();
        assert!(!f.measure(target, 0.075, true));
        assert_eq!(f.presented, target);
        assert_eq!(f.alphas(target, 0.075, true), (0.5, 0.5));
        assert!(f.measure(target, 0.15, true));
    }

    #[test]
    fn selectors_match_a_key_or_its_keyed_ancestors() {
        let path = "#0/scroll/#0/msg-42/#1/body";
        assert!(selects("body", path, Some("body")), "a plain key still matches");
        assert!(selects("msg-42/body", path, Some("body")), "unkeyed wrappers are skipped");
        assert!(selects("scroll/msg-42/body", path, Some("body")));
        assert!(!selects("msg-41/body", path, Some("body")));
        assert!(!selects("scroll/body", path, Some("body")), "the scope is the nearest keyed ancestors");
        assert!(!selects("msg-42", path, Some("body")));
        assert!(!selects("body", "#0/#1", None), "unkeyed nodes never match");
        assert!(!selects("x/msg-42/body", path, Some("body")), "more scope than ancestors");
    }

    #[test]
    fn progress_guards_nan_and_non_finite_times() {
        let target = Rect::new(120.0, 260.0, 400.0, 22.0);
        let mut f = flight();
        for reduced in [false, true] {
            assert_eq!(f.progress(f64::NAN, reduced), 0.0);
            assert_eq!(f.progress(f64::INFINITY, reduced), 1.0);
            assert_eq!(f.progress(f64::NEG_INFINITY, reduced), 0.0);
        }
        assert_eq!(f.progress(1e308, true), 1.0);
        assert_eq!(f.progress(-1e308, true), 0.0);

        for reduced in [false, true] {
            let (sa, ta) = f.alphas(target, f64::NAN, reduced);
            assert!(sa.is_finite() && (0.0..=1.0).contains(&sa));
            assert!(ta.is_finite() && (0.0..=1.0).contains(&ta));
            let _ = f.measure(target, f64::NAN, reduced);
            assert!(f.presented.x.is_finite() && f.presented.y.is_finite());
            assert!(f.presented.w.is_finite() && f.presented.h.is_finite());
        }

        for born in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let nf = TextFlight::new(
                "source".into(),
                "target".into(),
                Rect::new(40.0, 400.0, 500.0, 40.0),
                [40.0, 400.0, 540.0, 440.0],
                Vec::new(),
                2.0,
                born,
            );
            for now in [0.0, 0.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                for reduced in [false, true] {
                    let p = nf.progress(now, reduced);
                    assert!(
                        p.is_finite() && (0.0..=1.0).contains(&p),
                        "born={born} now={now} reduced={reduced} -> {p}"
                    );
                }
            }
        }
    }

    #[test]
    fn launch_rising_gated_records_clearance_and_gate() {
        let gate = crate::Live::new(1.0_f32);
        let mut tx = Tx::default();
        tx.launch_rising_gated("composer", "bubble", 96.0, gate.clone());
        let queued = tx.take_cold(|c| &mut c.launches);
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].source, "composer");
        assert_eq!(queued[0].target, "bubble");
        assert_eq!(queued[0].clearance, 96.0);
        let queued_gate = queued[0].gate.as_ref().expect("gate must be recorded");
        queued_gate.set(0.0);
        assert_eq!(gate.get(), 0.0, "queued gate must alias caller's Live handle");
    }
}
