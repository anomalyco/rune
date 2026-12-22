//! Direct streaming JSON encoder for [`Recording`].
//!
//! Drives [`JsonWriter`] directly over `&Recording` without allocating an intermediate
//! `rune_json::Value` tree, reuses a single hex scratch buffer across deduplicated `luma_pool`
//! entries (since [`JsonWriter`] exposes whole-string `str` rather than chunked string writes),
//! and buffers [`Write`] output in an 8 KiB stack-resident sink to avoid per-token `dyn Write`
//! dispatch. Object members follow the exact insertion order used by `rune_json::Value::Object`
//! so compact output stays byte-for-byte identical to the prior `json!`-based encoder.
//!
//! Free of `std::fs` and `PathBuf` so both native tooling and `wasm32` targets compile cleanly.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::{self, Write};
use std::sync::Arc;

use rune_json::{JsonError, JsonSink, JsonWriter};

use crate::color::Color;

use super::RECORDING_VERSION;
use super::super::paint::Paint;
use super::super::recording::{FrameMeta, PoseSample, Recording, Snap, Track};
use super::super::witness::{ExpectedEffect, RevealPredicate, WitnessSet};
use super::super::{Handover, ScrollSample};

const IO_BUF_CAP: usize = 8 * 1024;

type JsonResult = Result<(), JsonError>;

/// Stack-buffered 8 KiB adapter from `&mut dyn Write` to [`JsonSink`], latching the first error.
struct IoSink<'a> {
    out: &'a mut dyn Write,
    buf: [u8; IO_BUF_CAP],
    len: usize,
    err: Option<io::Error>,
}

impl IoSink<'_> {
    fn flush_buf(&mut self) {
        if self.err.is_some() || self.len == 0 {
            return;
        }
        let len = self.len;
        self.len = 0;
        if let Err(err) = self.out.write_all(&self.buf[..len]) {
            self.err = Some(err);
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if self.err.is_some() {
            return;
        }
        if bytes.len() >= IO_BUF_CAP {
            self.flush_buf();
            if self.err.is_none()
                && let Err(err) = self.out.write_all(bytes)
            {
                self.err = Some(err);
            }
            return;
        }
        if bytes.len() > IO_BUF_CAP - self.len {
            self.flush_buf();
            if self.err.is_some() {
                return;
            }
        }
        let end = self.len + bytes.len();
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
    }
}

impl JsonSink for IoSink<'_> {
    #[inline]
    fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    #[inline]
    fn push_char(&mut self, ch: char) {
        if ch.is_ascii() {
            if self.err.is_some() {
                return;
            }
            if self.len == IO_BUF_CAP {
                self.flush_buf();
                if self.err.is_some() {
                    return;
                }
            }
            self.buf[self.len] = ch as u8;
            self.len += 1;
        } else {
            let mut utf8 = [0u8; 4];
            self.push_bytes(ch.encode_utf8(&mut utf8).as_bytes());
        }
    }
}

pub(super) fn write_recording_io(rec: &Recording, out: &mut dyn Write) -> io::Result<()> {
    let mut sink = IoSink { out, buf: [0; IO_BUF_CAP], len: 0, err: None };
    let res = {
        let mut w = JsonWriter::compact(&mut sink);
        match write_recording(&mut w, rec) {
            Ok(()) => w.finish(),
            Err(e) => Err(e),
        }
    };
    if let Some(err) = sink.err {
        return Err(err);
    }
    res.map_err(io::Error::other)?;
    sink.flush_buf();
    if let Some(err) = sink.err {
        return Err(err);
    }
    sink.out.flush()
}

pub(super) fn write_recording<S: JsonSink>(w: &mut JsonWriter<'_, S>, rec: &Recording) -> JsonResult {
    w.begin_object()?;
    w.field_u64("version", u64::from(RECORDING_VERSION))?;
    field_f32s(w, "size", &[rec.size.0, rec.size.1])?;
    field_f64(w, "hz", rec.hz)?;
    w.field_u64("frames", rec.frames as u64)?;
    w.field_u64("start", rec.start as u64)?;
    field_array(w, "loads", &rec.loads, |w, &k| w.u64(k as u64))?;
    field_array(w, "inputs", &rec.inputs, |w, (k, s)| write_pair_str(w, *k, s))?;
    field_array(w, "awake", &rec.awake, |w, &b| w.bool(b))?;
    field_opt_usize(w, "quiet_from", rec.quiet_from)?;
    field_opt_usize(w, "semantic_end", rec.semantic_end)?;
    w.field_u64("drain_ticks", rec.drain_ticks as u64)?;
    field_opt_f32(w, "frame_budget_ms", rec.frame_budget_ms)?;
    w.field_bool("counts_roll", rec.counts_roll)?;
    field_array(w, "scrolled", &rec.scrolled, |w, &(flag, why)| {
        w.begin_array()?;
        w.bool(flag)?;
        w.u64(u64::from(why))?;
        w.end_array()
    })?;
    field_array(w, "instant", &rec.instant, |w, &b| w.bool(b))?;
    field_array(w, "tips", &rec.tips, |w, &tip| write_opt_arr4(w, tip))?;
    field_array(w, "handovers", &rec.handovers, write_handover)?;
    field_array(w, "scroll_tracks", &rec.scroll_tracks, |w, row| {
        write_array(w, row, write_scroll)
    })?;
    field_f32s(w, "frame_cpu_ms", &rec.frame_cpu_ms)?;
    field_array(w, "frame_meta", &rec.frame_meta, write_meta)?;
    write_arc_pool(w, "grid_pool", "grids", &rec.grids, |w, g| {
        w.begin_object()?;
        w.field_u64("w", g.w as u64)?;
        w.field_u64("h", g.h as u64)?;
        w.key("lab")?;
        w.begin_array()?;
        for &[l, a, b] in g.raw_lab() {
            w.i64(i64::from(l))?;
            w.i64(i64::from(a))?;
            w.i64(i64::from(b))?;
        }
        w.end_array()?;
        w.end_object()
    })?;
    let mut hex_buf = String::new();
    write_arc_pool(w, "luma_pool", "luma_frames", &rec.luma_frames, |w, lf| {
        encode_hex_into(&lf.luma, &mut hex_buf);
        w.begin_object()?;
        w.field_u64("w", u64::from(lf.w))?;
        w.field_u64("h", u64::from(lf.h))?;
        w.field_str("luma", &hex_buf)?;
        w.end_object()
    })?;
    drop(hex_buf);
    field_array(w, "tracks", &rec.tracks, write_track)?;
    w.key("witnesses")?;
    write_witnesses(w, &rec.witnesses)?;
    field_array(w, "invariants", &rec.invariants, |w, (frame, elem, detail, extra)| {
        w.begin_array()?;
        w.u64(*frame as u64)?;
        w.str(elem)?;
        w.str(detail)?;
        w.u64(*extra as u64)?;
        w.end_array()
    })?;
    w.end_object()
}

fn write_array<'a, S: JsonSink, T>(
    w: &mut JsonWriter<'a, S>,
    items: &[T],
    mut f: impl FnMut(&mut JsonWriter<'a, S>, &T) -> JsonResult,
) -> JsonResult {
    w.begin_array()?;
    for item in items {
        f(w, item)?;
    }
    w.end_array()
}

#[inline]
fn field_array<'a, S: JsonSink, T>(
    w: &mut JsonWriter<'a, S>,
    key: &str,
    items: &[T],
    f: impl FnMut(&mut JsonWriter<'a, S>, &T) -> JsonResult,
) -> JsonResult {
    w.key(key)?;
    write_array(w, items, f)
}

fn write_arc_pool<'a, S: JsonSink, T>(
    w: &mut JsonWriter<'a, S>,
    pool_key: &str,
    refs_key: &str,
    items: &[Option<Arc<T>>],
    mut write_item: impl FnMut(&mut JsonWriter<'a, S>, &T) -> JsonResult,
) -> JsonResult {
    let mut ids: HashMap<usize, usize> = HashMap::new();
    let mut refs: Vec<Option<usize>> = Vec::with_capacity(items.len());
    let mut next_id = 0usize;
    w.key(pool_key)?;
    w.begin_array()?;
    for opt in items {
        let Some(arc) = opt else {
            refs.push(None);
            continue;
        };
        let id = match ids.entry(Arc::as_ptr(arc).addr()) {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(e) => {
                let idx = next_id;
                next_id += 1;
                e.insert(idx);
                write_item(w, arc)?;
                idx
            }
        };
        refs.push(Some(id));
    }
    w.end_array()?;
    field_array(w, refs_key, &refs, |w, &id| match id {
        Some(idx) => w.u64(idx as u64),
        None => w.null(),
    })
}

fn encode_hex_into(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.clear();
    out.reserve(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(char::from(HEX[(b >> 4) as usize]));
        out.push(char::from(HEX[(b & 0x0f) as usize]));
    }
}

#[inline]
fn write_f64<S: JsonSink>(w: &mut JsonWriter<'_, S>, v: f64) -> JsonResult {
    if v.is_finite() {
        w.f64(v)
    } else if v.is_nan() {
        w.null()
    } else if v.is_sign_positive() {
        w.str("+inf")
    } else {
        w.str("-inf")
    }
}

#[inline]
fn write_f32<S: JsonSink>(w: &mut JsonWriter<'_, S>, v: f32) -> JsonResult {
    write_f64(w, f64::from(v))
}

#[inline]
fn field_f32<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, v: f32) -> JsonResult {
    w.key(key)?;
    write_f32(w, v)
}

#[inline]
fn field_f64<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, v: f64) -> JsonResult {
    w.key(key)?;
    write_f64(w, v)
}

#[inline]
fn field_opt_f32<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, v: Option<f32>) -> JsonResult {
    match v { Some(x) => field_f32(w, key, x), None => w.field_null(key) }
}

#[inline]
fn field_opt_f64<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, v: Option<f64>) -> JsonResult {
    match v { Some(x) => field_f64(w, key, x), None => w.field_null(key) }
}

#[inline]
fn field_opt_str<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, v: Option<&str>) -> JsonResult {
    match v { Some(s) => w.field_str(key, s), None => w.field_null(key) }
}

#[inline]
fn field_opt_usize<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, v: Option<usize>) -> JsonResult {
    match v { Some(n) => w.field_u64(key, n as u64), None => w.field_null(key) }
}

fn write_f32s<S: JsonSink>(w: &mut JsonWriter<'_, S>, vals: &[f32]) -> JsonResult {
    w.begin_array()?;
    for &v in vals {
        write_f32(w, v)?;
    }
    w.end_array()
}

#[inline]
fn field_f32s<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, vals: &[f32]) -> JsonResult {
    w.key(key)?;
    write_f32s(w, vals)
}

#[inline]
fn write_opt_arr4<S: JsonSink>(w: &mut JsonWriter<'_, S>, a: Option<[f32; 4]>) -> JsonResult {
    match a { Some(v) => write_f32s(w, &v), None => w.null() }
}

#[inline]
fn field_opt_arr4<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, a: Option<[f32; 4]>) -> JsonResult {
    match a { Some(v) => field_f32s(w, key, &v), None => w.field_null(key) }
}

#[inline]
fn write_color<S: JsonSink>(w: &mut JsonWriter<'_, S>, c: Color) -> JsonResult {
    write_f32s(w, &[c.r, c.g, c.b, c.a])
}

fn write_u64_pair<S: JsonSink>(w: &mut JsonWriter<'_, S>, a: u64, b: u64) -> JsonResult {
    w.begin_array()?;
    w.u64(a)?;
    w.u64(b)?;
    w.end_array()
}

fn write_pair_str<S: JsonSink>(w: &mut JsonWriter<'_, S>, k: usize, s: &str) -> JsonResult {
    w.begin_array()?;
    w.u64(k as u64)?;
    w.str(s)?;
    w.end_array()
}

fn write_snap_pair<S: JsonSink>(w: &mut JsonWriter<'_, S>, k: usize, s: &Snap) -> JsonResult {
    w.begin_array()?;
    w.u64(k as u64)?;
    write_snap(w, s)?;
    w.end_array()
}

#[inline]
fn field_opt_range<S: JsonSink>(w: &mut JsonWriter<'_, S>, key: &str, r: Option<(usize, usize)>) -> JsonResult {
    match r {
        Some((a, b)) => { w.key(key)?; write_u64_pair(w, a as u64, b as u64) }
        None => w.field_null(key),
    }
}

fn write_handover<S: JsonSink>(w: &mut JsonWriter<'_, S>, h: &Handover) -> JsonResult {
    w.begin_object()?;
    w.field_u64("frame", h.frame as u64)?;
    w.field_str("from", &h.from)?;
    w.field_str("to", &h.to)?;
    field_f32s(w, "from_rect", &h.from_rect)?;
    field_f32s(w, "to_rect", &h.to_rect)?;
    w.end_object()
}

fn write_snap<S: JsonSink>(w: &mut JsonWriter<'_, S>, s: &Snap) -> JsonResult {
    w.begin_object()?;
    field_f32s(w, "rect", &s.rect)?;
    field_f32s(w, "vis", &s.vis)?;
    field_opt_arr4(w, "text_rect", s.text_rect)?;
    field_opt_arr4(w, "raw_ink", s.raw_ink)?;
    field_f32s(w, "clip", &s.clip)?;
    field_f32(w, "op", s.op)?;
    field_f32(w, "eff_op", s.eff_op)?;
    field_f32(w, "scale", s.scale)?;
    w.field_u64("flags", u64::from(s.flags))?;
    field_f32(w, "phase", s.phase)?;
    field_f32s(w, "scrolled", &s.scrolled)?;
    field_f32(w, "stuck", s.stuck)?;
    w.field_u64("draw_order", u64::from(s.draw_order))?;
    w.end_object()
}

fn write_paint<S: JsonSink>(w: &mut JsonWriter<'_, S>, p: &Paint) -> JsonResult {
    w.begin_object()?;
    field_array(w, "colors", &p.colors, |w, &c| write_color(w, c))?;
    field_f32s(w, "sizes", &p.sizes)?;
    field_f32s(w, "corners", &p.corners)?;
    w.key("gradient_end")?;
    write_color(w, p.gradient_end)?;
    field_opt_arr4(w, "effect", p.effect)?;
    match p.image {
        Some((a, b)) => { w.key("image")?; write_u64_pair(w, a, b)?; }
        None => w.field_null("image")?,
    }
    w.field_u64("rank", u64::from(p.rank))?;
    w.field_u64("intent", u64::from(p.intent))?;
    w.field_u64("own_intent", u64::from(p.own_intent))?;
    w.field_bool("instant", p.instant)?;
    w.field_u64("at_once", u64::from(p.at_once))?;
    field_f32s(w, "pointer", &p.pointer)?;
    field_opt_arr4(w, "exact_px", p.exact_px)?;
    field_opt_arr4(w, "box_px", p.box_px)?;
    match &p.glyph_px {
        Some(g) => {
            w.key("glyph_px")?;
            w.begin_object()?;
            field_f32s(w, "bounds", &g.bounds)?;
            field_array(w, "origins", &g.origins, |w, xy| write_f32s(w, xy.as_slice()))?;
            w.end_object()?;
        }
        None => w.field_null("glyph_px")?,
    }
    w.end_object()
}

fn write_pose<S: JsonSink>(w: &mut JsonWriter<'_, S>, p: &PoseSample) -> JsonResult {
    w.begin_object()?;
    field_f32s(w, "target", &p.target)?;
    field_f32s(w, "velocity", &p.velocity)?;
    field_f32(w, "target_op", p.target_op)?;
    field_f32(w, "vel_op", p.vel_op)?;
    w.field_u64("spring_id", u64::from(p.spring_id))?;
    w.field_u64("transition_epoch", u64::from(p.transition_epoch))?;
    w.field_u64("intent", u64::from(p.intent))?;
    field_opt_usize(w, "last_retarget", p.last_retarget)?;
    field_opt_arr4(w, "endpoints", p.endpoints)?;
    w.end_object()
}

fn write_scroll<S: JsonSink>(w: &mut JsonWriter<'_, S>, s: &ScrollSample) -> JsonResult {
    w.begin_object()?;
    w.field_str("path", &s.path)?;
    field_f32(w, "offset_y", s.offset_y)?;
    field_f32(w, "max_y", s.max_y)?;
    w.field_bool("pinned", s.pinned)?;
    field_f32(w, "raw_offset_y", s.raw_offset_y)?;
    field_f32(w, "slack_y", s.slack_y)?;
    field_f32(w, "viewport_h", s.viewport_h)?;
    field_f32s(w, "viewport_rect", &s.viewport_rect)?;
    field_f32(w, "input_delta_y", s.input_delta_y)?;
    field_f32(w, "committed_keep_y", s.committed_keep_y)?;
    w.field_bool("user_scrolling", s.user_scrolling)?;
    field_opt_arr4(w, "painted_thumb", s.painted_thumb)?;
    field_opt_arr4(w, "painted_track", s.painted_track)?;
    match s.thumb_spec {
        Some((a, b, c)) => field_f32s(w, "thumb_spec", &[a, b, c])?,
        None => w.field_null("thumb_spec")?,
    }
    w.end_object()
}

fn write_meta<S: JsonSink>(w: &mut JsonWriter<'_, S>, m: &FrameMeta) -> JsonResult {
    w.begin_object()?;
    field_f64(w, "timestamp_s", m.timestamp_s)?;
    field_f32(w, "scale", m.scale)?;
    field_opt_str(w, "script_step", m.script_step.as_deref())?;
    w.field_u64("wake_sources", u64::from(m.wake_sources))?;
    field_opt_str(w, "wake_reason", m.wake_reason.as_deref())?;
    field_opt_f64(w, "wake_deadline_s", m.wake_deadline_s)?;
    w.field_bool("has_pending_wakes", m.has_pending_wakes)?;
    w.field_bool("animating", m.animating)?;
    w.field_u64("commit_why", u64::from(m.commit_why))?;
    w.end_object()
}

fn write_track<S: JsonSink>(w: &mut JsonWriter<'_, S>, t: &Track) -> JsonResult {
    w.begin_object()?;
    w.field_str("path", &t.path)?;
    w.field_str("semantic_id", &t.semantic_id)?;
    field_opt_usize(w, "parent", t.parent)?;
    w.field_str("role", t.role)?;
    field_opt_str(w, "text", t.text.as_deref())?;
    field_array(w, "words", &t.words, |w, (k, s)| write_pair_str(w, *k, s))?;
    field_array(w, "edits", &t.edits, |w, (k, s)| write_pair_str(w, *k, s))?;
    field_array(w, "frames", &t.frames, |w, (k, s)| write_snap_pair(w, *k, s))?;
    field_array(w, "paint", &t.paint, |w, p| match p {
        Some(paint) => write_paint(w, paint),
        None => w.null(),
    })?;
    field_array(w, "poses", &t.poses, |w, p| match p {
        Some(pose) => write_pose(w, pose),
        None => w.null(),
    })?;
    match t.last_live {
        Some((k, s)) => { w.key("last_live")?; write_snap_pair(w, k, &s)?; }
        None => w.field_null("last_live")?,
    }
    field_array(w, "lost_samples", &t.lost_samples, |w, (k, s)| write_snap_pair(w, *k, s))?;
    w.end_object()
}

fn write_witnesses<S: JsonSink>(w: &mut JsonWriter<'_, S>, ws: &WitnessSet) -> JsonResult {
    w.begin_object()?;
    w.field_bool("finish_snap_all", ws.finish_snap_all)?;
    field_array(w, "anchors", &ws.anchors, |w, a| {
        w.begin_object()?;
        w.field_str("label", &a.label)?;
        w.field_str("selector", &a.selector)?;
        field_opt_str(w, "viewport", a.viewport.as_deref())?;
        field_opt_range(w, "frames", a.frames)?;
        w.end_object()
    })?;
    field_array(w, "anchor_exemptions", &ws.anchor_exemptions, |w, e| {
        w.begin_object()?;
        w.field_str("viewport", &e.viewport)?;
        w.field_str("event", &e.event)?;
        w.key("frames")?;
        write_u64_pair(w, e.frames.0 as u64, e.frames.1 as u64)?;
        field_opt_f32(w, "expected_dy", e.expected_dy)?;
        w.end_object()
    })?;
    field_array(w, "folds", &ws.folds, |w, f| {
        w.begin_object()?;
        w.field_str("container", &f.container)?;
        field_opt_str(w, "header", f.header.as_deref())?;
        w.field_str("row_selector", &f.row_selector)?;
        field_f32(w, "min_body_pt", f.min_body_pt)?;
        w.field_bool("check_sticky_impact", f.check_sticky_impact)?;
        field_opt_range(w, "frames", f.frames)?;
        w.end_object()
    })?;
    field_array(w, "viewports", &ws.viewports, |w, vp| {
        w.begin_object()?;
        w.field_str("viewport", &vp.viewport)?;
        field_opt_str(w, "thumb", vp.thumb.as_deref())?;
        field_opt_str(w, "track", vp.track.as_deref())?;
        field_f32(w, "min_thumb_pt", vp.min_thumb_pt)?;
        field_f32(w, "clear_border_pt", vp.clear_border_pt)?;
        w.field_bool("snap_device_pixels", vp.snap_device_pixels)?;
        field_opt_range(w, "frames", vp.frames)?;
        w.end_object()
    })?;
    field_array(w, "alphas", &ws.alphas, |w, a| {
        w.begin_object()?;
        w.field_str("selector", &a.selector)?;
        field_opt_range(w, "frames", a.frames)?;
        w.end_object()
    })?;
    field_array(w, "exclusive_ink", &ws.exclusive_ink, |w, x| {
        w.begin_object()?;
        w.field_str("token", &x.token)?;
        field_array(w, "owners", &x.owners, |w, owner| w.str(owner))?;
        w.field_bool("allow_coincident_crossfade", x.allow_coincident_crossfade)?;
        w.field_bool("continuous", x.continuous)?;
        field_f32(w, "legible_alpha", x.legible_alpha)?;
        match &x.promised_destination {
            Some((k, s)) => { w.key("promised_destination")?; write_pair_str(w, *k, s)?; }
            None => w.field_null("promised_destination")?,
        }
        field_opt_range(w, "frames", x.frames)?;
        w.end_object()
    })?;
    field_array(w, "reveal_gates", &ws.reveal_gates, |w, g| {
        w.begin_object()?;
        w.field_str("dependent", &g.dependent)?;
        field_f32(w, "alpha_floor", g.alpha_floor)?;
        field_opt_range(w, "frames", g.frames)?;
        field_array(w, "predicates", &g.predicates, |w, p| {
            w.begin_object()?;
            match p {
                RevealPredicate::Retired { selector, max_op } => {
                    w.field_str("kind", "retired")?;
                    w.field_str("selector", selector)?;
                    field_f32(w, "max_op", *max_op)?;
                }
                RevealPredicate::AtRest { selector, tol_pt } => {
                    w.field_str("kind", "at_rest")?;
                    w.field_str("selector", selector)?;
                    field_f32(w, "tol_pt", *tol_pt)?;
                }
            }
            w.end_object()
        })?;
        w.end_object()
    })?;
    field_array(w, "edge_ports", &ws.edge_ports, |w, e| {
        w.begin_object()?;
        w.field_str("edge", &e.edge)?;
        w.field_str("from_node", &e.from_node)?;
        w.field_str("to_node", &e.to_node)?;
        field_f32(w, "max_gap_px", e.max_gap_px)?;
        field_opt_range(w, "frames", e.frames)?;
        w.end_object()
    })?;
    field_array(w, "raster_seams", &ws.raster_seams, |w, s| {
        w.begin_object()?;
        w.field_str("selector", &s.selector)?;
        field_f32(w, "line_drop_pt", s.line_drop_pt)?;
        field_f32(w, "max_luma_step", s.max_luma_step)?;
        field_opt_range(w, "frames", s.frames)?;
        w.end_object()
    })?;
    field_array(w, "actions", &ws.actions, |w, a| {
        w.begin_object()?;
        w.field_str("action", &a.action)?;
        w.field_u64("at_frame", a.at_frame as u64)?;
        w.field_u64("within_frames", a.within_frames as u64)?;
        w.key("effect")?;
        write_effect(w, &a.effect)?;
        w.end_object()
    })?;
    w.end_object()
}

fn write_effect<S: JsonSink>(w: &mut JsonWriter<'_, S>, effect: &ExpectedEffect) -> JsonResult {
    w.begin_object()?;
    match effect {
        ExpectedEffect::GeometryDelta { selector, min_delta_pt } => {
            w.field_str("kind", "geometry")?;
            w.field_str("selector", selector)?;
            field_f32(w, "min", *min_delta_pt)?;
        }
        ExpectedEffect::ClipDelta { selector, min_delta_pt } => {
            w.field_str("kind", "clip")?;
            w.field_str("selector", selector)?;
            field_f32(w, "min", *min_delta_pt)?;
        }
        ExpectedEffect::PresenceChange { selector, mounted } => {
            w.field_str("kind", "presence")?;
            w.field_str("selector", selector)?;
            w.field_bool("mounted", *mounted)?;
        }
        ExpectedEffect::OpacityDelta { selector, min_delta } => {
            w.field_str("kind", "opacity")?;
            w.field_str("selector", selector)?;
            field_f32(w, "min", *min_delta)?;
        }
        ExpectedEffect::AnyPresentedChange { selector } => {
            w.field_str("kind", "any")?;
            w.field_str("selector", selector)?;
        }
    }
    w.end_object()
}
