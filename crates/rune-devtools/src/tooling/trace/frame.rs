//! Per-frame motion trace records and their element IDs.

use std::fmt::Write as _;
use std::io::Write;

use rune_core::fx::{FxHashMap, FxHashSet};
use rune_json::{Value, json};

#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::runtime::Runtime;

use super::{CachedEffects, FrameTiming, Trace, r2, r2_f64};

impl Trace {
    #[doc(hidden)] pub fn id(&mut self, key: &str) -> u32 {
        if let Some(&id) = self.ids.get(key) {
            return id;
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).expect("trace element id overflow");
        self.ids.insert(key.to_owned(), id);
        id
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn frame<S>(&mut self, rt: &mut Runtime<S>, t_ms: f64, cpu_ms: f64) {
        self.frame_timed_core(rt.core_mut(), t_ms, cpu_ms, FrameTiming::default());
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn frame_timed<S>(&mut self, rt: &mut Runtime<S>, t_ms: f64, cpu_ms: f64, timing: FrameTiming) {
        self.frame_timed_core(rt.core_mut(), t_ms, cpu_ms, timing);
    }

    #[doc(hidden)] pub fn frame_timed_core(&mut self, rt: &mut crate::runtime::RuntimeCore, t_ms: f64, cpu_ms: f64, timing: FrameTiming) {
        self.write_header();
        let els = rt.elements();
        let settled = rt.settled;
        let mut metas = Vec::new();
        let mut changed = Vec::new();
        let mut scrolled = Vec::new();
        let mut seen = FxHashSet::default();
        let effects_epoch = self.effects_epoch;
        let mut effects_removed = false;
        // A virtual list's invisible estimated extent changes when rows are measured or the
        // window rebases. Record the actual row surfaces, not that bookkeeping rectangle.
        let all = self.all;
        let traced = |e: &crate::runtime::ElementInfo| (all || e.key.is_some() || e.trace_name.is_some()) && !e.virtual_extent;
        let blank = rt.blank_leaves();
        let cut_intents = rt.trace_cut_intents();
        for e in els.iter().filter(|e| traced(e)) {
            let id = self.id(&e.path);
            let name = e.trace_name.unwrap_or(&e.path);
            let (class, host) = e.trace_namespace.unwrap_or(("rune", "rune"));
            seen.insert(id);
            let (described_stale, name_changed) = match self.described.get(&id) {
                Some(old) => {
                    let renamed = old.0 != name;
                    (renamed || old.1 != class || old.2 != host, renamed)
                }
                None => (true, true),
            };
            if described_stale {
                self.described.insert(id, (name.to_owned(), class, host));
                let mut meta = json!({ "id": id, "cls": class, "nm": name, "host": host, "role": e.role });
                if let Some(p) = e.parent.and_then(|p| els.get(p)).filter(|p| traced(p)) {
                    meta["pv"] = self.id(&p.path).into();
                }
                metas.push(meta);
            }
            // Reuse formatted effect-channel names while the element's trace name holds so steady
            // frames allocate nothing and only call `channels.owner` on first finite registration,
            // rename, or after another element's effect channel is removed.
            let mut inserted = false;
            let entry = self.effects.entry(id).or_insert_with(|| {
                inserted = true;
                CachedEffects {
                    names: [format!("{name}.scale"), format!("{name}.blur")],
                    owned_mask: 0,
                    epoch: effects_epoch,
                }
            });
            if !inserted && name_changed && entry.names[0].strip_suffix(".scale") != Some(name) {
                let next = [format!("{name}.scale"), format!("{name}.blur")];
                for old in entry.names.iter().filter(|n| !next.contains(n)) {
                    self.channels.remove(old);
                    effects_removed = true;
                }
                entry.names = next;
                entry.owned_mask = 0;
                entry.epoch = effects_epoch;
            } else if entry.epoch != effects_epoch {
                entry.owned_mask = 0;
                entry.epoch = effects_epoch;
            }
            for (bit, idx, value, unit) in [(1u8, 0usize, e.scale, "ratio"), (2u8, 1usize, e.blur, "pt")] {
                let channel = entry.names[idx].as_str();
                self.channels.sample(channel, "position", value);
                if value.is_finite() && (entry.owned_mask & bit) == 0 {
                    self.channels.owner(channel, id, unit);
                    entry.owned_mask |= bit;
                }
            }
            let [x, y, w, h] = e.rect;
            // A settle commit is a deliberate cut (everything lands at once); a growth row reveals
            // its content by growing; reveals fade words in.
            use rune_motion::{Intent as I, flags as F};
            let clipped = e.rect.iter().zip(e.visible.iter()).any(|(a, b)| (a - b).abs() > 0.5);
            let mut intent = e.live_intent | cut_intents.get(e.path.as_str()).copied().unwrap_or(0);
            if settled {
                intent |= I::POSITION | I::SIZE | I::TRANSITION | I::REVEAL;
            }
            // Reduced motion deliberately cuts geometry. Opacity still needs to fade;
            // do not declare transition/opacity intent for the whole reduced-motion tree.
            if rt.reduced_motion {
                intent |= I::POSITION | I::SIZE;
            }
            if e.revealing {
                intent |= I::REVEAL;
            }
            if e.in_growing_row {
                intent |= I::SIZE | I::REVEAL;
            }
            let flags = if e.moving || e.in_growing_row { F::ANIMATED } else { 0 }
                | if e.scrolling { F::SCROLLING } else { 0 }
                | if clipped { F::CLIPPED } else { 0 }
                | if blank.contains(e.path.as_str()) { F::BLANK } else { 0 }
                | if e.loop_phase.is_some() { F::LOOPING } else { 0 }
                | if e.flying { F::FLYING } else { 0 }
                | intent << 8;
            let q = [
                (f64::from(x) * 100.0).round() as i64,
                (f64::from(y) * 100.0).round() as i64,
                (f64::from(w) * 100.0).round() as i64,
                (f64::from(h) * 100.0).round() as i64,
                (f64::from(e.opacity) * 1000.0).round() as i64,
                (f64::from(e.radius) * 100.0).round() as i64,
            ];
            let sc = e.scrolled.map(|v| (f64::from(v) * 100.0).round() as i64);
            if self.scrolled.get(&id).copied().unwrap_or_default() != sc {
                scrolled.push(json!([id, r2(e.scrolled[0]), r2(e.scrolled[1])]));
                if sc == [0; 2] { self.scrolled.remove(&id); } else { self.scrolled.insert(id, sc); }
            }
            let state = (q, flags, e.visible.map(|v| (v * 100.0).round() as i64));
            if self.states.get(&id) != Some(&state) {
                self.states.insert(id, state);
                let mut row = vec![
                    json!(id),
                    json!(r2(x)),
                    json!(r2(y)),
                    json!(r2(w)),
                    json!(r2(h)),
                    json!((f64::from(e.opacity) * 1000.0).round() / 1000.0),
                    json!(r2(e.radius)),
                    json!(flags),
                ];
                if clipped {
                    row.extend(e.visible.map(|v| json!(r2(v))));
                }
                changed.push(Value::Array(row));
            }
        }
        let gone: Vec<u32> = self.states.keys().copied().filter(|id| !seen.contains(id)).collect();
        // A settle, instant_changes, MotionIntent::CUT, or unseen removal unmounts at once: a cut at its last place.
        let mut cut_gone: FxHashMap<u32, u32> = FxHashMap::default();
        if !gone.is_empty() && !settled {
            for (path, &bits) in rt.trace_gone_cuts() {
                if let Some(&id) = self.ids.get(path.as_str()) {
                    *cut_gone.entry(id).or_default() |= bits;
                }
            }
        }
        let mut cuts = Vec::new();
        for id in &gone {
            self.described.remove(id);
            self.scrolled.remove(id);
            if let Some(effects) = self.effects.remove(id) {
                for name in effects.names { self.channels.remove(&name); }
                effects_removed = true;
            }
            let cut_bits = if settled {
                Some(rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY)
            } else {
                cut_gone.get(id).copied()
            };
            if let Some((q, ..)) = self.states.remove(id)
                && let Some(bits) = cut_bits
            {
                let [x, y, w, h] = [q[0], q[1], q[2], q[3]].map(|v| v as f64 / 100.0);
                cuts.push(json!([id, x, y, w, h, bits, 0]));
            }
        }
        let mut handovers = Vec::new();
        for h in rt.matched_handovers() {
            let from_id = self.ids.get(&h.from).copied();
            let to_id = self.ids.get(&h.to).copied();
            if from_id.is_none() && to_id.is_none() {
                continue;
            }
            handovers.push(json!({
                "from": from_id,
                "to": to_id,
                "from_rect": h.from_rect.map(r2),
                "to_rect": h.to_rect.map(r2),
            }));
        }
        if effects_removed {
            self.effects_epoch = self.effects_epoch.wrapping_add(1);
        }
        if !gone.is_empty() {
            self.ids.retain(|_, id| seen.contains(id));
        }

        let mut line = json!({ "t": (t_ms * 1000.0).round() / 1000.0, "n": 1 });
        // A fresh destination ends a trajectory, even when it came from streamed data rather
        // than a key. Keep this separate from input: it never excuses a jump or lost velocity.
        let mut goals = Vec::new();
        for (path, goal) in rt.trace_goals() {
            let Some(&id) = self.ids.get(path) else { continue };
            let q = goal.map(|v| (f64::from(v) * 10000.0).round() as i64);
            if let Some(old) = self.goals.insert(id, q) {
                let scale = u8::from(old[6] != q[6]) * 15;
                let position = u8::from(old[0] != q[0] || old[4] != q[4]) | (u8::from(old[1] != q[1] || old[5] != q[5]) * 2);
                let own = position | scale | (u8::from(old[2] != q[2]) * 4) | (u8::from(old[3] != q[3]) * 8);
                if own != 0 { goals.push(json!([id, own, position | scale])); }
            }
        }
        self.goals.retain(|id, _| seen.contains(id));
        if !goals.is_empty() { line["retarget"] = goals.into(); }
        // motion-lint's touch count: motion under a held press follows the hand.
        if rt.pressing() {
            line["k"] = 1.into();
        }
        let (edges, position_error) = rt.scene.sampling_error();
        let retarget = rt.scene.store_mut().take_retarget_audit();
        let decode_ms = rt.paint.take_video_decode_ms();
        let ui_cpu_ms = (cpu_ms - decode_ms).max(0.0);
        let mut quality = json!({
            "cpu_ms": ui_cpu_ms, "scene_edges": edges, "position_error_px": position_error,
            "retarget_lanes": retarget.lanes, "velocity_error_pt_s": retarget.max_velocity_error,
            "animating": rt.animating,
            "why": crate::runtime::AnimSource::names(if rt.animating { rt.anim_sources() } else { 0 }),
        });
        if decode_ms > 0.0 {
            quality["decode_ms"] = json!(decode_ms);
        }
        line["quality"] = quality;
        // What the motion store spent this frame on, by traced element id (or path when untraced).
        let touched = rt.touched_tracks();
        if !touched.is_empty() {
            line["tk"] = touched.into_iter().map(|(path, prop, active)| {
                let who = self.ids.get(&path).map_or_else(|| json!(path), |&id| json!(id));
                json!([who, prop, u8::from(active)])
            }).collect::<Vec<_>>().into();
        }
        let events = std::mem::take(&mut rt.events);
        if !events.is_empty() {
            line["ev"] = events.into();
        }
        if !metas.is_empty() {
            line["m"] = metas.into();
        }
        if !changed.is_empty() {
            line["e"] = changed.into();
        }
        if !gone.is_empty() {
            line["g"] = gone.into();
        }
        if !handovers.is_empty() {
            line["handover"] = handovers.into();
        }
        if let Some(kind) = rt.take_commit_kind() {
            line["commit"] = kind.into();
        }
        if rt.reduced_motion {
            line["reduced_motion"] = true.into();
        }
        let launch_evs = rt.take_launch_trace_events();
        if !launch_evs.is_empty() {
            line["launches"] = launch_evs
                .into_iter()
                .map(|ev| {
                    let mut o = json!({ "ev": ev.ev, "target": ev.target });
                    if let Some(from) = ev.from { o["from"] = json!(from.map(r2)); }
                    if let Some(fc) = ev.from_clip { o["from_clip"] = json!(fc.map(r2)); }
                    if let Some(st) = ev.start { o["start"] = json!(st.map(r2)); }
                    if let Some(to) = ev.to { o["to"] = json!(to.map(r2)); }
                    if let Some(r) = ev.reason { o["reason"] = r.into(); }
                    o
                })
                .collect::<Vec<_>>()
                .into();
        }
        // How far scrolling carries each element, when that changed: [id, x, y] in points.
        if !scrolled.is_empty() {
            line["sc"] = scrolled.into();
        }
        if !cuts.is_empty() {
            line["ai"] = cuts.into();
        }
        if let Some(channels) = rt.trace_channels() {
            for (&name, &(kind, value)) in channels { self.channels.sample(name, kind, value); }
        }
        let mut line = line.to_string();
        line.pop(); // Append scalar fields to the same frame object.
        self.channels.write_json(&mut line);
        if let Some(target) = timing.target_ms.filter(|t| t.is_finite()) {
            write!(line, r#","target_ms":{target}"#).ok();
        }
        if let Some(hz) = timing.hz.filter(|hz| hz.is_finite() && *hz > 0.0).map(r2_f64).filter(|&hz| hz > 0.0 && hz != self.hz) {
            self.hz = hz;
            write!(line, r#","hz":{hz}"#).ok();
        }
        if let Some(presents) = self.presents.as_mut() {
            presents.push(line, timing.drawable, timing.continuous, &mut self.out);
            return;
        }
        line.push('}');
        writeln!(self.out, "{line}").ok();
    }
}
