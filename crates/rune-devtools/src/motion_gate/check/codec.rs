//! Versioned lossless JSON serialization and offline replay (`check_json`) for [`Recording`].
//!
//! Free of `std::fs` and `PathBuf` so both native tooling and `wasm32` targets can serialize and
//! replay full presented-frame recordings bit-accurately, including deduplicated [`raster::Grid`]
//! tables, `NaN` sentinels, [`Paint`] + [`GlyphProbe`], [`PoseSample`], [`ScrollSample`],
//! [`FrameMeta`], and [`WitnessSet`].

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;

use rune_json::{Value, json};

use crate::color::Color;

use super::paint::{COLORS, GlyphProbe, Paint, SIZES};
use super::recording::{FrameMeta, LumaFrame, PoseSample, Recording, Snap, Track, semantic_id_of};
use super::witness::{dec_witnesses, enc_witnesses};
use super::{Finding, Handover, ScrollSample, check, raster};

/// Schema version of lossless [`Recording`] JSON exports.
pub const RECORDING_VERSION: u32 = 2;

#[inline]
#[doc(hidden)] pub fn enc_f32(v: f32) -> Value {
    if v.is_finite() {
        json!(f64::from(v))
    } else if v.is_nan() {
        Value::Null
    } else if v.is_sign_positive() {
        json!("+inf")
    } else {
        json!("-inf")
    }
}

#[inline]
#[doc(hidden)] pub fn dec_f32(v: &Value) -> Result<f32, String> {
    if v.is_null() {
        return Ok(f32::NAN);
    }
    if let Some(d) = v.as_f64() {
        return Ok(d as f32);
    }
    match v.as_str() {
        Some("+inf") => Ok(f32::INFINITY),
        Some("-inf") => Ok(f32::NEG_INFINITY),
        _ => Err(format!("expected float or null, got {v}")),
    }
}

#[inline]
fn enc_f64(v: f64) -> Value {
    if v.is_finite() {
        json!(v)
    } else if v.is_nan() {
        Value::Null
    } else if v.is_sign_positive() {
        json!("+inf")
    } else {
        json!("-inf")
    }
}

#[inline]
fn dec_f64(v: &Value) -> Result<f64, String> {
    if v.is_null() {
        return Ok(f64::NAN);
    }
    if let Some(d) = v.as_f64() {
        return Ok(d);
    }
    match v.as_str() {
        Some("+inf") => Ok(f64::INFINITY),
        Some("-inf") => Ok(f64::NEG_INFINITY),
        _ => Err(format!("expected f64, got {v}")),
    }
}

fn enc_arr4(a: [f32; 4]) -> Value {
    json!([enc_f32(a[0]), enc_f32(a[1]), enc_f32(a[2]), enc_f32(a[3])])
}

fn dec_arr4(v: &Value) -> Result<[f32; 4], String> {
    let a = v.as_array().ok_or_else(|| format!("expected 4-array, got {v}"))?;
    if a.len() != 4 {
        return Err(format!("expected 4 elements, got {}", a.len()));
    }
    Ok([dec_f32(&a[0])?, dec_f32(&a[1])?, dec_f32(&a[2])?, dec_f32(&a[3])?])
}

fn enc_opt_arr4(a: Option<[f32; 4]>) -> Value {
    a.map_or(Value::Null, enc_arr4)
}

fn dec_opt_arr4(v: &Value) -> Result<Option<[f32; 4]>, String> {
    if v.is_null() { Ok(None) } else { dec_arr4(v).map(Some) }
}

fn enc_color(c: Color) -> Value {
    enc_arr4([c.r, c.g, c.b, c.a])
}

fn dec_color(v: &Value) -> Result<Color, String> {
    let [r, g, b, a] = dec_arr4(v)?;
    Ok(Color { r, g, b, a })
}

fn resolve_role(s: &str) -> &'static str {
    crate::a11y::roles::intern_role(s).unwrap_or(match s {
        "scroll-bar" => "scroll-bar",
        _ => "group",
    })
}

fn enc_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_nibble(b: u8) -> Result<u8, &'static str> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("invalid hex digit in luma buffer"),
    }
}

fn dec_luma_bytes(v: &Value, expected: usize) -> Result<Vec<u8>, String> {
    if let Some(hex) = v.as_str() {
        let want_hex = expected.checked_mul(2).ok_or("luma hex length overflow")?;
        if hex.len() != want_hex {
            return Err("luma hex length mismatch".into());
        }
        let mut out = Vec::with_capacity(expected);
        for pair in hex.as_bytes().chunks_exact(2) {
            out.push((hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?);
        }
        return Ok(out);
    }
    let arr = v.as_array().ok_or("luma buffer must be hex string or byte array")?;
    if arr.len() != expected {
        return Err("luma byte length mismatch".into());
    }
    let mut out = Vec::with_capacity(expected);
    for item in arr {
        let u = item.as_u64().ok_or("luma byte")?;
        out.push(u8::try_from(u).map_err(|_| "luma byte out of range")?);
    }
    Ok(out)
}

fn enc_snap(s: &Snap) -> Value {
    json!({
        "rect": enc_arr4(s.rect), "vis": enc_arr4(s.vis),
        "text_rect": enc_opt_arr4(s.text_rect), "raw_ink": enc_opt_arr4(s.raw_ink),
        "clip": enc_arr4(s.clip), "op": enc_f32(s.op), "eff_op": enc_f32(s.eff_op),
        "scale": enc_f32(s.scale), "flags": s.flags, "phase": enc_f32(s.phase),
        "scrolled": [enc_f32(s.scrolled[0]), enc_f32(s.scrolled[1])],
        "stuck": enc_f32(s.stuck), "draw_order": s.draw_order,
    })
}

fn dec_snap(v: &Value) -> Result<Snap, String> {
    let sc = v["scrolled"].as_array().ok_or("snap missing scrolled")?;
    Ok(Snap {
        rect: dec_arr4(&v["rect"])?,
        vis: dec_arr4(&v["vis"])?,
        text_rect: dec_opt_arr4(&v["text_rect"])?,
        raw_ink: dec_opt_arr4(&v["raw_ink"])?,
        clip: if v.get("clip").is_some() { dec_arr4(&v["clip"])? } else { [f32::NAN; 4] },
        op: dec_f32(&v["op"])?,
        eff_op: if v.get("eff_op").is_some() { dec_f32(&v["eff_op"])? } else { f32::NAN },
        scale: dec_f32(&v["scale"])?,
        flags: v["flags"].as_u64().ok_or("snap flags")? as u8,
        phase: dec_f32(&v["phase"])?,
        scrolled: [
            sc.first().map_or(Ok(0.0), dec_f32)?,
            sc.get(1).map_or(Ok(0.0), dec_f32)?,
        ],
        stuck: dec_f32(&v["stuck"])?,
        draw_order: v.get("draw_order").and_then(Value::as_u64).unwrap_or(0) as u32,
    })
}

fn enc_paint(p: &Paint) -> Value {
    let colors: Vec<Value> = p.colors.into_iter().map(enc_color).collect();
    let sizes: Vec<Value> = p.sizes.into_iter().map(enc_f32).collect();
    let glyph = p.glyph_px.as_ref().map(|g| {
        let origins: Vec<Value> = g.origins.iter().map(|&[x, y]| json!([enc_f32(x), enc_f32(y)])).collect();
        json!({ "bounds": enc_arr4(g.bounds), "origins": origins })
    });
    json!({
        "colors": colors,
        "sizes": sizes,
        "corners": enc_arr4(p.corners),
        "gradient_end": enc_color(p.gradient_end),
        "effect": enc_opt_arr4(p.effect),
        "image": p.image.map(|(a, b)| json!([a, b])),
        "rank": p.rank,
        "intent": p.intent,
        "own_intent": p.own_intent,
        "instant": p.instant,
        "at_once": p.at_once,
        "pointer": [enc_f32(p.pointer[0]), enc_f32(p.pointer[1])],
        "exact_px": enc_opt_arr4(p.exact_px),
        "box_px": enc_opt_arr4(p.box_px),
        "glyph_px": glyph,
    })
}

fn dec_paint(v: &Value) -> Result<Paint, String> {
    let ca = v["colors"].as_array().ok_or("paint colors")?;
    if ca.len() != COLORS {
        return Err("paint colors len".into());
    }
    let mut colors = [Color::TRANSPARENT; COLORS];
    for (dst, val) in colors.iter_mut().zip(ca) {
        *dst = dec_color(val)?;
    }
    let sa = v["sizes"].as_array().ok_or("paint sizes")?;
    if sa.len() != SIZES {
        return Err("paint sizes len".into());
    }
    let mut sizes = [0.0; SIZES];
    for (dst, val) in sizes.iter_mut().zip(sa) {
        *dst = dec_f32(val)?;
    }
    let ptr = v["pointer"].as_array().ok_or("paint pointer")?;
    let image = if v["image"].is_null() {
        None
    } else {
        let pair = v["image"].as_array().ok_or("paint image")?;
        Some((
            pair.first().and_then(Value::as_u64).ok_or("image.0")?,
            pair.get(1).and_then(Value::as_u64).ok_or("image.1")?,
        ))
    };
    let glyph_px = if v["glyph_px"].is_null() {
        None
    } else {
        let bounds = dec_arr4(&v["glyph_px"]["bounds"])?;
        let oa = v["glyph_px"]["origins"].as_array().ok_or("glyph origins")?;
        let mut origins = Vec::with_capacity(oa.len());
        for pair in oa {
            let arr = pair.as_array().ok_or("glyph origin pair")?;
            origins.push([
                dec_f32(arr.first().ok_or("gx")?)?,
                dec_f32(arr.get(1).ok_or("gy")?)?,
            ]);
        }
        Some(GlyphProbe { bounds, origins: Arc::from(origins) })
    };
    Ok(Paint {
        colors,
        sizes,
        corners: dec_arr4(&v["corners"])?,
        gradient_end: dec_color(&v["gradient_end"])?,
        effect: dec_opt_arr4(&v["effect"])?,
        image,
        rank: v["rank"].as_u64().unwrap_or(0) as u32,
        intent: v["intent"].as_u64().unwrap_or(0) as u16,
        own_intent: v.get("own_intent").and_then(Value::as_u64).unwrap_or(0) as u16,
        instant: v["instant"].as_bool().unwrap_or(false),
        at_once: v["at_once"].as_u64().unwrap_or(0) as u16,
        pointer: [
            dec_f32(ptr.first().ok_or("ptr.0")?)?,
            dec_f32(ptr.get(1).ok_or("ptr.1")?)?,
        ],
        exact_px: dec_opt_arr4(&v["exact_px"])?,
        box_px: dec_opt_arr4(&v["box_px"])?,
        glyph_px,
    })
}

fn enc_pose(p: &PoseSample) -> Value {
    json!({
        "target": enc_arr4(p.target), "velocity": enc_arr4(p.velocity),
        "target_op": enc_f32(p.target_op), "vel_op": enc_f32(p.vel_op),
        "spring_id": p.spring_id, "transition_epoch": p.transition_epoch,
        "intent": p.intent, "last_retarget": p.last_retarget,
        "endpoints": enc_opt_arr4(p.endpoints),
    })
}

fn dec_pose(v: &Value) -> Result<PoseSample, String> {
    Ok(PoseSample {
        target: dec_arr4(&v["target"])?,
        velocity: dec_arr4(&v["velocity"])?,
        target_op: dec_f32(&v["target_op"])?,
        vel_op: dec_f32(&v["vel_op"])?,
        spring_id: v["spring_id"].as_u64().unwrap_or(0) as u32,
        transition_epoch: v["transition_epoch"].as_u64().unwrap_or(0) as u32,
        intent: v["intent"].as_u64().unwrap_or(0) as u32,
        last_retarget: v["last_retarget"].as_u64().map(|x| x as usize),
        endpoints: dec_opt_arr4(&v["endpoints"])?,
    })
}

fn enc_scroll(s: &ScrollSample) -> Value {
    json!({
        "path": &s.path, "offset_y": enc_f32(s.offset_y), "max_y": enc_f32(s.max_y),
        "pinned": s.pinned, "raw_offset_y": enc_f32(s.raw_offset_y), "slack_y": enc_f32(s.slack_y),
        "viewport_h": enc_f32(s.viewport_h), "viewport_rect": enc_arr4(s.viewport_rect),
        "input_delta_y": enc_f32(s.input_delta_y), "committed_keep_y": enc_f32(s.committed_keep_y),
        "user_scrolling": s.user_scrolling, "painted_thumb": enc_opt_arr4(s.painted_thumb),
        "painted_track": enc_opt_arr4(s.painted_track),
        "thumb_spec": s.thumb_spec.map(|(a, b, c)| json!([enc_f32(a), enc_f32(b), enc_f32(c)])),
    })
}

fn dec_scroll(v: &Value) -> Result<ScrollSample, String> {
    let thumb_spec = if v.get("thumb_spec").is_none_or(Value::is_null) {
        None
    } else {
        let a = v["thumb_spec"].as_array().ok_or("thumb_spec")?;
        Some((
            dec_f32(a.first().ok_or("ts.0")?)?,
            dec_f32(a.get(1).ok_or("ts.1")?)?,
            a.get(2).map_or(Ok(0.0), dec_f32)?,
        ))
    };
    let offset_y = dec_f32(&v["offset_y"])?;
    Ok(ScrollSample {
        path: v["path"].as_str().ok_or("scroll path")?.to_owned(),
        offset_y,
        max_y: dec_f32(&v["max_y"])?,
        pinned: v["pinned"].as_bool().unwrap_or(false),
        raw_offset_y: v.get("raw_offset_y").map_or(Ok(offset_y), dec_f32)?,
        slack_y: v.get("slack_y").map_or(Ok(0.0), dec_f32)?,
        viewport_h: v.get("viewport_h").map_or(Ok(0.0), dec_f32)?,
        viewport_rect: v.get("viewport_rect").map_or(Ok([0.0; 4]), dec_arr4)?,
        input_delta_y: v.get("input_delta_y").map_or(Ok(0.0), dec_f32)?,
        committed_keep_y: v.get("committed_keep_y").map_or(Ok(0.0), dec_f32)?,
        user_scrolling: v.get("user_scrolling").and_then(Value::as_bool).unwrap_or(false),
        painted_thumb: v.get("painted_thumb").map_or(Ok(None), dec_opt_arr4)?,
        painted_track: v.get("painted_track").map_or(Ok(None), dec_opt_arr4)?,
        thumb_spec,
    })
}

fn enc_meta(m: &FrameMeta) -> Value {
    json!({
        "timestamp_s": enc_f64(m.timestamp_s),
        "scale": enc_f32(m.scale),
        "script_step": m.script_step.as_deref(),
        "wake_sources": m.wake_sources,
        "wake_reason": m.wake_reason.as_deref(),
        "wake_deadline_s": m.wake_deadline_s.map(enc_f64),
        "has_pending_wakes": m.has_pending_wakes,
        "animating": m.animating,
        "commit_why": m.commit_why,
    })
}

fn dec_meta(v: &Value) -> Result<FrameMeta, String> {
    let wake_deadline_s = match v.get("wake_deadline_s") {
        None | Some(Value::Null) => None,
        Some(val) => Some(dec_f64(val)?),
    };
    Ok(FrameMeta {
        timestamp_s: dec_f64(&v["timestamp_s"])?,
        scale: dec_f32(&v["scale"])?,
        script_step: v["script_step"].as_str().map(str::to_owned),
        wake_sources: v["wake_sources"].as_u64().unwrap_or(0) as u16,
        wake_reason: v["wake_reason"].as_str().map(str::to_owned),
        wake_deadline_s,
        has_pending_wakes: v["has_pending_wakes"].as_bool().unwrap_or(false),
        animating: v["animating"].as_bool().unwrap_or(false),
        commit_why: v["commit_why"].as_u64().unwrap_or(0) as u16,
    })
}

#[doc(hidden)] pub fn enc_range(r: Option<(usize, usize)>) -> Value {
    r.map_or(Value::Null, |(a, b)| json!([a, b]))
}

#[doc(hidden)] pub fn dec_range(v: &Value) -> Result<Option<(usize, usize)>, String> {
    if v.is_null() {
        return Ok(None);
    }
    let a = v.as_array().ok_or("expected frame range [a, b]")?;
    Ok(Some((
        a.first().and_then(Value::as_u64).ok_or("range.0")? as usize,
        a.get(1).and_then(Value::as_u64).ok_or("range.1")? as usize,
    )))
}

impl Recording {
    /// Serializes this recording into a versioned, lossless JSON document.
    pub fn to_json(&self) -> String {
        rune_json::to_string(&self.encode_json()).expect("in-memory Recording::to_json")
    }

    /// Streams a versioned, lossless JSON document of this recording into `out`.
    pub fn write_json(&self, out: &mut dyn Write) -> std::io::Result<()> {
        struct IoSink<'a> { out: &'a mut dyn Write, err: Option<std::io::Error> }
        impl rune_json::JsonSink for IoSink<'_> {
            fn push_str(&mut self, s: &str) {
                if self.err.is_none() { self.err = self.out.write_all(s.as_bytes()).err(); }
            }
            fn push_char(&mut self, ch: char) { self.push_str(ch.encode_utf8(&mut [0u8; 4])); }
        }
        let mut sink = IoSink { out, err: None };
        let res = {
            let mut w = rune_json::JsonWriter::compact(&mut sink);
            match w.value(&self.encode_json()) { Ok(()) => w.finish(), Err(e) => Err(e) }
        };
        if let Some(err) = sink.err { return Err(err); }
        res.map_err(std::io::Error::other)?;
        sink.out.flush()
    }

    fn encode_json(&self) -> Value {
        fn enc_arc_pool<T>(items: &[Option<Arc<T>>], mut enc: impl FnMut(&T) -> Value) -> (Vec<Value>, Vec<Value>) {
            let (mut pool, mut ids, mut refs) = (Vec::new(), HashMap::new(), Vec::with_capacity(items.len()));
            for opt in items {
                match opt {
                    None => refs.push(Value::Null),
                    Some(arc) => {
                        let id = *ids.entry(Arc::as_ptr(arc).addr()).or_insert_with(|| {
                            let idx = pool.len();
                            pool.push(enc(arc));
                            idx
                        });
                        refs.push(json!(id));
                    }
                }
            }
            (pool, refs)
        }
        let (grid_pool, grid_refs) = enc_arc_pool(&self.grids, |g| {
            let cells: Vec<i16> = g.raw_lab().iter().flat_map(|c| *c).collect();
            json!({ "w": g.w, "h": g.h, "lab": cells })
        });
        let (luma_pool, luma_refs) = enc_arc_pool(&self.luma_frames, |lf| {
            json!({ "w": lf.w, "h": lf.h, "luma": enc_hex(&lf.luma) })
        });

        let enc_pairs = |ps: &[(usize, String)]| ps.iter().map(|(k, s)| json!([k, s])).collect::<Vec<_>>();
        let tracks: Vec<Value> = self
            .tracks
            .iter()
            .map(|t| {
                json!({
                    "path": &t.path,
                    "semantic_id": &t.semantic_id,
                    "parent": t.parent,
                    "role": t.role,
                    "text": t.text.as_deref(),
                    "words": enc_pairs(&t.words),
                    "edits": enc_pairs(&t.edits),
                    "frames": t.frames.iter().map(|(k, s)| json!([k, enc_snap(s)])).collect::<Vec<_>>(),
                    "paint": t.paint.iter().map(|p| p.as_ref().map_or(Value::Null, enc_paint)).collect::<Vec<_>>(),
                    "poses": t.poses.iter().map(|p| p.as_ref().map_or(Value::Null, enc_pose)).collect::<Vec<_>>(),
                    "last_live": t.last_live.map(|(k, s)| json!([k, enc_snap(&s)])),
                    "lost_samples": t.lost_samples.iter().map(|(k, s)| json!([k, enc_snap(s)])).collect::<Vec<_>>(),
                })
            })
            .collect();

        let doc = json!({
            "version": RECORDING_VERSION,
            "size": [enc_f32(self.size.0), enc_f32(self.size.1)],
            "hz": enc_f64(self.hz),
            "frames": self.frames,
            "start": self.start,
            "loads": &self.loads,
            "inputs": enc_pairs(&self.inputs),
            "awake": &self.awake,
            "quiet_from": self.quiet_from,
            "semantic_end": self.semantic_end,
            "drain_ticks": self.drain_ticks,
            "frame_budget_ms": self.frame_budget_ms.map(enc_f32),
            "counts_roll": self.counts_roll,
            "scrolled": self.scrolled.iter().map(|&(a, b)| json!([a, b])).collect::<Vec<_>>(),
            "instant": &self.instant,
            "tips": self.tips.iter().copied().map(enc_opt_arr4).collect::<Vec<_>>(),
            "handovers": self.handovers.iter().map(|h| json!({
                "frame": h.frame, "from": &h.from, "to": &h.to,
                "from_rect": enc_arr4(h.from_rect), "to_rect": enc_arr4(h.to_rect),
            })).collect::<Vec<_>>(),
            "scroll_tracks": self.scroll_tracks.iter().map(|row| row.iter().map(enc_scroll).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "frame_cpu_ms": self.frame_cpu_ms.iter().copied().map(enc_f32).collect::<Vec<_>>(),
            "frame_meta": self.frame_meta.iter().map(enc_meta).collect::<Vec<_>>(),
            "grid_pool": grid_pool,
            "grids": grid_refs,
            "luma_pool": luma_pool,
            "luma_frames": luma_refs,
            "tracks": tracks,
            "witnesses": enc_witnesses(&self.witnesses),
            "invariants": self.invariants.iter().map(|(a, b, c, d)| json!([a, b, c, d])).collect::<Vec<_>>(),
        });
        doc
    }

    /// Deserializes a versioned JSON recording for offline [`check`] replay.
    pub fn from_json(json_str: &str) -> Result<Self, String> {
        let v = rune_json::parse_owned(json_str).map_err(|e| format!("invalid JSON: {e}"))?;
        Self::from_json_value(&v)
    }

    /// Reads and deserializes a versioned JSON recording from `input`.
    pub fn read_json(input: &mut dyn Read) -> Result<Self, String> {
        let mut buf = String::new();
        input.read_to_string(&mut buf).map_err(|e| format!("invalid JSON: {e}"))?;
        let v = rune_json::parse_owned(&buf).map_err(|e| format!("invalid JSON: {e}"))?;
        Self::from_json_value(&v)
    }

    fn from_json_value(v: &Value) -> Result<Self, String> {
        let ver = v["version"].as_u64().ok_or("missing recording version")? as u32;
        if ver != RECORDING_VERSION && ver != 1 {
            return Err(format!("unsupported recording version {ver}"));
        }
        let sz = v["size"].as_array().ok_or("recording size")?;
        let size = (
            dec_f32(sz.first().ok_or("size.0")?)?,
            dec_f32(sz.get(1).ok_or("size.1")?)?,
        );
        let hz = dec_f64(&v["hz"])?;
        let mut rec = Recording::new(size, hz);
        rec.frames = v["frames"].as_u64().ok_or("frames")? as usize;
        rec.start = v["start"].as_u64().unwrap_or(0) as usize;
        if let Some(arr) = v["loads"].as_array() {
            rec.loads = arr.iter().filter_map(|x| x.as_u64().map(|u| u as usize)).collect();
        }
        if let Some(arr) = v["inputs"].as_array() {
            for item in arr {
                let p = item.as_array().ok_or("input pair")?;
                rec.inputs.push((
                    p.first().and_then(Value::as_u64).ok_or("input frame")? as usize,
                    p.get(1).and_then(Value::as_str).ok_or("input label")?.to_owned(),
                ));
            }
        }
        if let Some(arr) = v["awake"].as_array() {
            rec.awake = arr.iter().map(|b| b.as_bool().unwrap_or(false)).collect();
        }
        rec.quiet_from = v["quiet_from"].as_u64().map(|u| u as usize);
        rec.semantic_end = v.get("semantic_end").and_then(Value::as_u64).map(|u| u as usize);
        rec.drain_ticks = v.get("drain_ticks").and_then(Value::as_u64).map_or(120, |u| u as usize);
        rec.frame_budget_ms = match v.get("frame_budget_ms") {
            None | Some(Value::Null) => None,
            Some(val) => Some(dec_f32(val)?),
        };
        rec.counts_roll = v["counts_roll"].as_bool().unwrap_or(false);
        if let Some(arr) = v["scrolled"].as_array() {
            for item in arr {
                let p = item.as_array().ok_or("scrolled pair")?;
                rec.scrolled.push((
                    p.first().and_then(Value::as_bool).unwrap_or(false),
                    p.get(1).and_then(Value::as_u64).unwrap_or(0) as u16,
                ));
            }
        }
        if let Some(arr) = v["instant"].as_array() {
            rec.instant = arr.iter().map(|b| b.as_bool().unwrap_or(false)).collect();
        }
        if let Some(arr) = v["tips"].as_array() {
            for t in arr {
                rec.tips.push(dec_opt_arr4(t)?);
            }
        }
        if let Some(arr) = v["handovers"].as_array() {
            for h in arr {
                rec.handovers.push(Handover {
                    frame: h["frame"].as_u64().ok_or("handover frame")? as usize,
                    from: h["from"].as_str().ok_or("handover from")?.to_owned(),
                    to: h["to"].as_str().ok_or("handover to")?.to_owned(),
                    from_rect: dec_arr4(&h["from_rect"])?,
                    to_rect: dec_arr4(&h["to_rect"])?,
                });
            }
        }
        if let Some(arr) = v["scroll_tracks"].as_array() {
            for row in arr {
                let ra = row.as_array().ok_or("scroll_tracks row")?;
                let mut frame_row = Vec::with_capacity(ra.len());
                for s in ra {
                    frame_row.push(dec_scroll(s)?);
                }
                rec.scroll_tracks.push(frame_row);
            }
        }
        if let Some(arr) = v["frame_cpu_ms"].as_array() {
            for x in arr {
                rec.frame_cpu_ms.push(dec_f32(x)?);
            }
        }
        if let Some(arr) = v.get("frame_meta").and_then(Value::as_array) {
            for m in arr {
                rec.frame_meta.push(dec_meta(m)?);
            }
        }

        let mut pool: Vec<Arc<raster::Grid>> = Vec::new();
        if let Some(arr) = v.get("grid_pool").and_then(Value::as_array) {
            for g in arr {
                let w = usize::try_from(g["w"].as_u64().ok_or("grid w")?).map_err(|_| "grid w overflow")?;
                let h = usize::try_from(g["h"].as_u64().ok_or("grid h")?).map_err(|_| "grid h overflow")?;
                let flat = g["lab"].as_array().ok_or("grid lab")?;
                let cells = w.checked_mul(h).ok_or("grid dimensions overflow")?;
                let flat_expected = cells.checked_mul(3).ok_or("grid lab size overflow")?;
                if flat.len() != flat_expected {
                    return Err("grid lab length mismatch".into());
                }
                let mut lab = Vec::with_capacity(cells);
                for chunk in flat.chunks_exact(3) {
                    lab.push([
                        chunk[0].as_i64().ok_or("lab.0")? as i16,
                        chunk[1].as_i64().ok_or("lab.1")? as i16,
                        chunk[2].as_i64().ok_or("lab.2")? as i16,
                    ]);
                }
                pool.push(Arc::new(raster::Grid::from_raw_lab(w, h, lab)));
            }
        }
        if let Some(arr) = v.get("grids").and_then(Value::as_array) {
            for gr in arr {
                if gr.is_null() {
                    rec.grids.push(None);
                } else {
                    let idx = usize::try_from(gr.as_u64().ok_or("grid index")?).map_err(|_| "grid index overflow")?;
                    let arc = pool.get(idx).ok_or("grid index out of bounds")?.clone();
                    rec.grids.push(Some(arc));
                }
            }
        }

        let mut luma_pool: Vec<Arc<LumaFrame>> = Vec::new();
        if let Some(arr) = v.get("luma_pool").and_then(Value::as_array) {
            for lf in arr {
                let w = u32::try_from(lf["w"].as_u64().ok_or("luma w")?).map_err(|_| "luma w overflow")?;
                let h = u32::try_from(lf["h"].as_u64().ok_or("luma h")?).map_err(|_| "luma h overflow")?;
                let pixels = (w as usize).checked_mul(h as usize).ok_or("luma dimensions overflow")?;
                let luma = dec_luma_bytes(&lf["luma"], pixels)?;
                luma_pool.push(Arc::new(LumaFrame { w, h, luma }));
            }
        }
        if let Some(arr) = v.get("luma_frames").and_then(Value::as_array) {
            for lr in arr {
                if lr.is_null() {
                    rec.luma_frames.push(None);
                } else {
                    let idx = usize::try_from(lr.as_u64().ok_or("luma index")?).map_err(|_| "luma index overflow")?;
                    let arc = luma_pool.get(idx).ok_or("luma index out of bounds")?.clone();
                    rec.luma_frames.push(Some(arc));
                }
            }
        }

        let decode_pairs = |val: &Value| -> Result<Vec<(usize, String)>, String> {
            let Some(arr) = val.as_array() else { return Ok(Vec::new()) };
            let mut out = Vec::with_capacity(arr.len());
            for p in arr {
                let pa = p.as_array().ok_or("word pair")?;
                out.push((
                    pa.first().and_then(Value::as_u64).ok_or("word frame")? as usize,
                    pa.get(1).and_then(Value::as_str).ok_or("word text")?.to_owned(),
                ));
            }
            Ok(out)
        };

        for (ti, tv) in v["tracks"].as_array().ok_or("tracks")?.iter().enumerate() {
            let path = tv["path"].as_str().ok_or("track path")?.to_owned();
            let semantic_id = tv
                .get("semantic_id")
                .and_then(Value::as_str)
                .map_or_else(|| semantic_id_of(&path, None, None, None), str::to_owned);
            let mut frames = Vec::new();
            for pair in tv["frames"].as_array().ok_or("track frames")? {
                let pa = pair.as_array().ok_or("frame pair")?;
                frames.push((
                    pa.first().and_then(Value::as_u64).ok_or("fk")? as usize,
                    dec_snap(pa.get(1).ok_or("fsnap")?)?,
                ));
            }
            let mut paint = Vec::new();
            if let Some(pa) = tv.get("paint").and_then(Value::as_array) {
                for pv in pa {
                    paint.push(if pv.is_null() { None } else { Some(dec_paint(pv)?) });
                }
            }
            let mut poses = Vec::new();
            if let Some(pa) = tv.get("poses").and_then(Value::as_array) {
                for pv in pa {
                    poses.push(if pv.is_null() { None } else { Some(dec_pose(pv)?) });
                }
            }
            let last_live = if tv.get("last_live").is_none_or(Value::is_null) {
                None
            } else {
                let pa = tv["last_live"].as_array().ok_or("last_live")?;
                Some((
                    pa.first().and_then(Value::as_u64).ok_or("ll.0")? as usize,
                    dec_snap(pa.get(1).ok_or("ll.1")?)?,
                ))
            };
            let mut lost_samples = Vec::new();
            if let Some(la) = tv.get("lost_samples").and_then(Value::as_array) {
                for pair in la {
                    let pa = pair.as_array().ok_or("lost pair")?;
                    lost_samples.push((
                        pa.first().and_then(Value::as_u64).ok_or("ls.0")? as usize,
                        dec_snap(pa.get(1).ok_or("ls.1")?)?,
                    ));
                }
            }
            let parent = match tv.get("parent") {
                None | Some(Value::Null) => None,
                Some(pv) => {
                    let raw = pv.as_u64().ok_or("track parent must be uint or null")?;
                    Some(usize::try_from(raw).map_err(|_| "track parent index overflow")?)
                }
            };
            rec.index.insert(path.clone(), ti);
            rec.tracks.push(Track {
                path,
                semantic_id,
                parent,
                role: resolve_role(tv["role"].as_str().unwrap_or("group")),
                frames,
                text: tv["text"].as_str().map(str::to_owned),
                words: decode_pairs(&tv["words"])?,
                edits: decode_pairs(&tv["edits"])?,
                paint,
                poses,
                last_live,
                lost_samples,
            });
        }
        validate_track_parents(&rec.tracks)?;

        if let Some(wv) = v.get("witnesses") {
            rec.witnesses = dec_witnesses(wv)?;
        }
        if let Some(arr) = v.get("invariants").and_then(Value::as_array) {
            for item in arr {
                let ia = item.as_array().ok_or("invariant tuple")?;
                rec.invariants.push((
                    ia.first().and_then(Value::as_u64).ok_or("inv.0")? as usize,
                    ia.get(1).and_then(Value::as_str).ok_or("inv.1")?.to_owned(),
                    ia.get(2).and_then(Value::as_str).ok_or("inv.2")?.to_owned(),
                    ia.get(3).and_then(Value::as_u64).unwrap_or(0) as usize,
                ));
            }
        }
        Ok(rec)
    }
}

fn validate_track_parents(tracks: &[Track]) -> Result<(), String> {
    let n = tracks.len();
    for t in tracks {
        if let Some(p) = t.parent
            && p >= n
        {
            return Err(format!("track {:?} parent index {p} out of bounds ({n})", t.path));
        }
    }
    let mut visit = vec![0u8; n];
    for start in 0..n {
        if visit[start] == 2 {
            continue;
        }
        let mut cur = start;
        while visit[cur] == 0 {
            visit[cur] = 1;
            let Some(p) = tracks[cur].parent else { break };
            if visit[p] == 1 {
                return Err(format!("cyclic track parent chain involving {:?}", tracks[cur].path));
            }
            cur = p;
        }
        let mut cur = start;
        while visit[cur] == 1 {
            visit[cur] = 2;
            let Some(p) = tracks[cur].parent else { break };
            cur = p;
        }
    }
    Ok(())
}

/// Offline replay entry point: parses a versioned [`Recording`] JSON document and runs [`check`].
pub fn check_json(json_str: &str) -> Result<Vec<Finding>, String> {
    let rec = Recording::from_json(json_str)?;
    Ok(check(&rec))
}
