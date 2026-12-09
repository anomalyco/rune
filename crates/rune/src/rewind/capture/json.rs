//! Zero-DOM canonical JSON writer and early-abort byte counter for `.runecap` v1 payloads.
//!
//! Object keys are emitted in strict ASCII lexicographical order so the serialized payload is
//! byte-for-byte identical to canonical `serde_json::Value` serialization without allocating a DOM
//! tree.

use std::io::{self, Write};

use super::format::semantic_flags_bits;
use super::{
    CaptureError, FrameIntervalSample, ObservedEvent, ObservedEventKind, PerfObservation,
    RUNECAP_HEADER_LEN, Runecap, SemanticDelta, SemanticFlags, SemanticNode, SemanticNodeUpdate,
    TimelineElement, TimelineFrame, UnsupportedFeature,
};

/// Bitmask selecting which variable-length top-level arrays to emit as `[]` while measuring.
#[derive(Clone, Copy)]
pub(super) struct SkipMask(u8);

impl SkipMask {
    pub(super) const NONE: Self = Self(0);
    pub(super) const SEMANTIC_DELTAS: Self = Self(1 << 0);
    pub(super) const OBSERVED_EVENTS: Self = Self(1 << 1);
    pub(super) const TIMELINE_FRAMES: Self = Self(1 << 2);
    pub(super) const TIMELINE_ELEMENTS: Self = Self(1 << 3);
    pub(super) const SEMANTIC_NODES: Self = Self(1 << 4);
    pub(super) const PERF_OBSERVATIONS: Self = Self(1 << 5);
    pub(super) const FRAME_INTERVALS: Self = Self(1 << 6);

    #[inline]
    const fn has(self, bit: Self) -> bool {
        self.0 & bit.0 != 0
    }

    #[inline]
    pub(super) const fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[inline]
pub(super) fn decimal_digits_u64(v: u64) -> usize {
    if v == 0 { 1 } else { (v.ilog10() as usize) + 1 }
}

#[inline]
fn decimal_digits_i32(v: i32) -> usize {
    decimal_digits_u64(u64::from(v.unsigned_abs())) + usize::from(v < 0)
}

#[inline]
fn is_plain_json_str(s: &str) -> bool {
    s.bytes().all(|b| b >= 0x20 && b != b'"' && b != b'\\')
}

pub(super) trait JsonSink {
    fn is_overflowed(&self) -> bool;
    fn push_byte(&mut self, b: u8);
    fn push_bytes(&mut self, bytes: &[u8]);
    fn write_u64(&mut self, v: u64);
    fn write_i32(&mut self, v: i32);
    fn write_str_json(&mut self, s: &str) -> Result<(), CaptureError>;
    fn write_f64_json(&mut self, v: f64) -> Result<(), CaptureError>;

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }

    #[inline]
    fn write_bool(&mut self, v: bool) {
        self.push_bytes(if v { b"true" } else { b"false" });
    }

    #[inline]
    fn write_opt_str_json(&mut self, s: Option<&str>) -> Result<(), CaptureError> {
        match s {
            Some(text) => self.write_str_json(text),
            None => {
                self.push_bytes(b"null");
                Ok(())
            }
        }
    }

    #[inline]
    fn write_f32_json(&mut self, v: f32) -> Result<(), CaptureError> {
        // Widen to f64 to match `serde_json::json!(f32)` byte-for-byte with zero double rounding.
        self.write_f64_json(f64::from(v))
    }

    #[inline]
    fn kv_u64(&mut self, prefix: &[u8], v: u64) {
        self.push_bytes(prefix);
        self.write_u64(v);
    }

    #[inline]
    fn kv_u32(&mut self, prefix: &[u8], v: u32) {
        self.push_bytes(prefix);
        self.write_u32(v);
    }

    #[inline]
    fn kv_bool(&mut self, prefix: &[u8], v: bool) {
        self.push_bytes(prefix);
        self.write_bool(v);
    }

    #[inline]
    fn kv_f64(&mut self, prefix: &[u8], v: f64) -> Result<(), CaptureError> {
        self.push_bytes(prefix);
        self.write_f64_json(v)
    }

    #[inline]
    fn kv_str(&mut self, prefix: &[u8], s: &str) -> Result<(), CaptureError> {
        self.push_bytes(prefix);
        self.write_str_json(s)
    }
}

pub(super) struct ByteCounter {
    pub(super) len: usize,
    limit: usize,
}

impl ByteCounter {
    #[inline]
    pub(super) const fn new(limit: usize) -> Self {
        Self { len: 0, limit }
    }
}

impl Write for ByteCounter {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.len = self.len.saturating_add(buf.len());
        Ok(buf.len())
    }

    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl JsonSink for ByteCounter {
    #[inline]
    fn is_overflowed(&self) -> bool {
        self.len > self.limit
    }

    #[inline]
    fn push_byte(&mut self, _b: u8) {
        self.len = self.len.saturating_add(1);
    }

    #[inline]
    fn push_bytes(&mut self, bytes: &[u8]) {
        self.len = self.len.saturating_add(bytes.len());
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.len = self.len.saturating_add(decimal_digits_u64(v));
    }

    #[inline]
    fn write_i32(&mut self, v: i32) {
        self.len = self.len.saturating_add(decimal_digits_i32(v));
    }

    #[inline]
    fn write_str_json(&mut self, s: &str) -> Result<(), CaptureError> {
        if is_plain_json_str(s) {
            self.len = self.len.saturating_add(s.len()).saturating_add(2);
            Ok(())
        } else {
            serde_json::to_writer(self, s).map_err(|e| CaptureError::InvalidPayload(e.to_string()))
        }
    }

    #[inline]
    fn write_f64_json(&mut self, v: f64) -> Result<(), CaptureError> {
        if v.is_finite() {
            serde_json::to_writer(self, &v).map_err(|e| CaptureError::InvalidPayload(e.to_string()))
        } else {
            self.len = self.len.saturating_add(4);
            Ok(())
        }
    }
}

pub(super) struct BufSink<'a>(pub(super) &'a mut Vec<u8>);

impl JsonSink for BufSink<'_> {
    #[inline]
    fn is_overflowed(&self) -> bool {
        false
    }

    #[inline]
    fn push_byte(&mut self, b: u8) {
        self.0.push(b);
    }

    #[inline]
    fn push_bytes(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    #[inline]
    fn write_u64(&mut self, mut v: u64) {
        if v == 0 {
            self.0.push(b'0');
            return;
        }
        let mut buf = [0u8; 20];
        let mut i = buf.len();
        while v > 0 {
            i -= 1;
            buf[i] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        self.0.extend_from_slice(&buf[i..]);
    }

    #[inline]
    fn write_i32(&mut self, v: i32) {
        if v < 0 {
            self.0.push(b'-');
        }
        self.write_u64(u64::from(v.unsigned_abs()));
    }

    #[inline]
    fn write_str_json(&mut self, s: &str) -> Result<(), CaptureError> {
        if is_plain_json_str(s) {
            self.0.push(b'"');
            self.0.extend_from_slice(s.as_bytes());
            self.0.push(b'"');
            Ok(())
        } else {
            serde_json::to_writer(&mut *self.0, s)
                .map_err(|e| CaptureError::InvalidPayload(e.to_string()))
        }
    }

    #[inline]
    fn write_f64_json(&mut self, v: f64) -> Result<(), CaptureError> {
        if v.is_finite() {
            serde_json::to_writer(&mut *self.0, &v)
                .map_err(|e| CaptureError::InvalidPayload(e.to_string()))
        } else {
            self.0.extend_from_slice(b"null");
            Ok(())
        }
    }
}

fn write_flags<S: JsonSink>(s: &mut S, f: &SemanticFlags) {
    s.kv_u32(b"{\"b\":", semantic_flags_bits(f));
    if let Some(exp) = f.expanded {
        s.kv_bool(b",\"exp\":", exp);
    }
    if let Some(lvl) = f.level {
        s.kv_u32(b",\"lvl\":", lvl);
    }
    s.push_byte(b'}');
}

pub(super) fn write_semantic_node<S: JsonSink>(
    s: &mut S,
    n: &SemanticNode,
) -> Result<(), CaptureError> {
    s.push_bytes(b"{\"f\":");
    write_flags(s, &n.flags);
    s.kv_u32(b",\"id\":", n.id);
    if let Some(name) = &n.static_name {
        s.kv_str(b",\"name\":", name)?;
    }
    s.push_bytes(b",\"o\":");
    s.write_i32(n.opacity_q);
    if let Some(parent) = n.parent {
        s.kv_u32(b",\"p\":", parent);
    }
    s.push_bytes(b",\"r\":[");
    for (i, &val) in n.rect_q.iter().enumerate() {
        if i > 0 {
            s.push_byte(b',');
        }
        s.write_i32(val);
    }
    s.kv_str(b"],\"role\":", &n.role)?;
    s.push_byte(b'}');
    Ok(())
}

fn write_semantic_update<S: JsonSink>(
    s: &mut S,
    u: &SemanticNodeUpdate,
) -> Result<(), CaptureError> {
    s.push_bytes(b"{\"changedFields\":[");
    for (i, field) in u.changed_fields.iter().enumerate() {
        if i > 0 {
            s.push_byte(b',');
        }
        s.write_str_json(field)?;
    }
    s.push_bytes(b"],\"node\":");
    write_semantic_node(s, &u.node)?;
    s.push_byte(b'}');
    Ok(())
}

pub(super) fn write_semantic_delta<S: JsonSink>(
    s: &mut S,
    d: &SemanticDelta,
) -> Result<(), CaptureError> {
    s.push_bytes(b"{\"added\":");
    write_array(s, &d.added, false, write_semantic_node)?;
    if s.is_overflowed() {
        return Ok(());
    }
    s.kv_u64(b",\"baseRevision\":", d.base_revision);
    s.push_bytes(b",\"removed\":");
    write_array(s, &d.removed, false, |sink, &id| {
        sink.write_u32(id);
        Ok(())
    })?;
    if s.is_overflowed() {
        return Ok(());
    }
    s.kv_u64(b",\"revision\":", d.revision);
    s.push_bytes(b",\"updated\":");
    write_array(s, &d.updated, false, write_semantic_update)?;
    s.push_byte(b'}');
    Ok(())
}

pub(super) fn write_observed_event<S: JsonSink>(
    s: &mut S,
    ev: &ObservedEvent,
) -> Result<(), CaptureError> {
    let (k, a, b) = match ev.kind {
        ObservedEventKind::PointerButton { pressed } => ("ptr_btn", u64::from(pressed), 0u64),
        ObservedEventKind::PointerMove => ("ptr_move", 0, 0),
        ObservedEventKind::Wheel => ("wheel", 0, 0),
        ObservedEventKind::Touch => ("touch", 0, 0),
        ObservedEventKind::Gesture => ("gesture", 0, 0),
        ObservedEventKind::Focused(v) => ("focused", u64::from(v), 0),
        ObservedEventKind::Occluded(v) => ("occluded", u64::from(v), 0),
        ObservedEventKind::Resized { width, height } => {
            ("resized", u64::from(width), u64::from(height))
        }
        ObservedEventKind::ScaleFactorChanged { scale_q } => ("scale", u64::from(scale_q), 0),
        ObservedEventKind::CloseRequested => ("close_req", 0, 0),
    };
    s.push_byte(b'[');
    s.write_u32(ev.frame_index);
    s.push_byte(b',');
    s.write_str_json(k)?;
    s.push_byte(b',');
    s.write_u64(a);
    s.push_byte(b',');
    s.write_u64(b);
    s.push_byte(b']');
    Ok(())
}

pub(super) fn write_frame_interval<S: JsonSink>(
    s: &mut S,
    iv: &FrameIntervalSample,
) -> Result<(), CaptureError> {
    s.push_byte(b'[');
    s.write_u64(iv.frame_index);
    s.push_byte(b',');
    s.write_f32_json(iv.dt_ms)?;
    s.push_byte(b']');
    Ok(())
}

pub(super) fn write_perf_observation<S: JsonSink>(
    s: &mut S,
    p: &PerfObservation,
) -> Result<(), CaptureError> {
    s.kv_str(b"{\"d\":", &p.detail_code)?;
    s.kv_u32(b",\"f\":", p.frame_index);
    s.kv_str(b",\"k\":", &p.kind)?;
    s.push_bytes(b",\"ms\":");
    match p.value_ms {
        Some(ms) => s.write_f32_json(ms)?,
        None => s.push_bytes(b"null"),
    }
    s.push_byte(b'}');
    Ok(())
}

pub(super) fn write_timeline_element<S: JsonSink>(
    s: &mut S,
    el: &TimelineElement,
) -> Result<(), CaptureError> {
    s.kv_u32(b"{\"id\":", el.id);
    if let Some(name) = &el.static_name {
        s.kv_str(b",\"name\":", name)?;
    }
    if let Some(q) = el.initial_q {
        s.push_bytes(b",\"q\":[");
        for (i, &val) in q.iter().enumerate() {
            if i > 0 {
                s.push_byte(b',');
            }
            s.write_i32(val);
        }
        s.push_byte(b']');
    }
    s.push_byte(b'}');
    Ok(())
}

pub(super) fn write_timeline_frame<S: JsonSink>(
    s: &mut S,
    f: &TimelineFrame,
) -> Result<(), CaptureError> {
    s.push_byte(b'[');
    s.write_f64_json(f.rel_ms)?;
    s.push_bytes(b",[");
    for (i, d) in f.deltas.iter().enumerate() {
        if i > 0 {
            s.push_byte(b',');
        }
        s.push_byte(b'[');
        s.write_u32(d.id);
        s.push_byte(b',');
        s.write_u64(u64::from(d.mask));
        s.push_byte(b',');
        s.push_byte(if d.jump { b'1' } else { b'0' });
        s.push_bytes(b",[");
        let mut first = true;
        for (bit, &val) in d.values.iter().enumerate() {
            if d.mask & (1 << bit) != 0 {
                if !first {
                    s.push_byte(b',');
                }
                first = false;
                s.write_i32(val);
            }
        }
        s.push_bytes(b"]]");
        if s.is_overflowed() {
            return Ok(());
        }
    }
    s.push_bytes(b"]]");
    Ok(())
}

fn write_unsupported<S: JsonSink>(s: &mut S, u: &UnsupportedFeature) -> Result<(), CaptureError> {
    s.kv_u32(b"{\"count\":", u.count);
    s.kv_str(b",\"feature\":", &u.feature)?;
    s.push_bytes(b",\"sampleId\":");
    match u.sample_capture_id {
        Some(id) => s.write_u32(id),
        None => s.push_bytes(b"null"),
    }
    s.push_byte(b'}');
    Ok(())
}

fn write_array<S: JsonSink, T>(
    s: &mut S,
    items: &[T],
    skip: bool,
    mut write_item: impl FnMut(&mut S, &T) -> Result<(), CaptureError>,
) -> Result<(), CaptureError> {
    s.push_byte(b'[');
    if !skip {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                s.push_byte(b',');
            }
            write_item(s, item)?;
            if s.is_overflowed() {
                return Ok(());
            }
        }
    }
    s.push_byte(b']');
    Ok(())
}

pub(super) fn write_runecap_json<S: JsonSink>(
    s: &mut S,
    cap: &Runecap,
    skip: SkipMask,
) -> Result<(), CaptureError> {
    // Keys are emitted in strict ASCII lexicographical order to match canonical `serde_json`.
    s.kv_str(b"{\"captureKind\":", &cap.capture_kind)?;

    let cov = &cap.coverage;
    s.kv_u64(b",\"coverage\":{\"droppedEvents\":", cov.dropped_events);
    s.kv_u64(b",\"droppedIntervals\":", cov.dropped_intervals);
    s.kv_u64(b",\"droppedOldestFrames\":", cov.dropped_oldest_frames);
    s.kv_u64(
        b",\"droppedPerfObservations\":",
        cov.dropped_perf_observations,
    );
    s.kv_u64(b",\"droppedSemanticDeltas\":", cov.dropped_semantic_deltas);
    s.kv_u64(b",\"droppedSemanticNodes\":", cov.dropped_semantic_nodes);
    s.kv_u64(b",\"observedElements\":", cov.observed_elements);
    s.kv_u64(b",\"observedEvents\":", cov.observed_events);
    s.kv_u64(b",\"observedFrames\":", cov.observed_frames);
    s.kv_u64(b",\"observedIntervals\":", cov.observed_intervals);
    s.kv_u64(
        b",\"observedPerfObservations\":",
        cov.observed_perf_observations,
    );
    s.kv_u64(
        b",\"observedSemanticDeltas\":",
        cov.observed_semantic_deltas,
    );
    s.kv_u64(b",\"observedSemanticNodes\":", cov.observed_semantic_nodes);
    s.kv_f64(b",\"observedWindowSecs\":", cov.observed_window_secs)?;
    s.kv_u32(b",\"retainedElements\":", cov.retained_elements);
    s.kv_u32(b",\"retainedEvents\":", cov.retained_events);
    s.kv_u32(b",\"retainedFrames\":", cov.retained_frames);
    s.kv_u32(b",\"retainedIntervals\":", cov.retained_intervals);
    s.kv_u32(
        b",\"retainedPerfObservations\":",
        cov.retained_perf_observations,
    );
    s.kv_u32(
        b",\"retainedSemanticDeltas\":",
        cov.retained_semantic_deltas,
    );
    s.kv_u32(b",\"retainedSemanticNodes\":", cov.retained_semantic_nodes);
    s.kv_f64(b",\"retainedWindowSecs\":", cov.retained_window_secs)?;

    s.kv_bool(b"},\"exactReplaySupported\":", cap.exact_replay_supported);

    s.push_bytes(b",\"frameIntervals\":");
    write_array(
        s,
        &cap.frame_intervals,
        skip.has(SkipMask::FRAME_INTERVALS),
        write_frame_interval,
    )?;
    if s.is_overflowed() {
        return Ok(());
    }

    let id = &cap.identity;
    s.push_bytes(b",\"identity\":{\"buildId\":");
    s.write_opt_str_json(id.build_id.as_deref())?;
    s.kv_u64(b",\"commitRevision\":", id.commit_revision);
    s.kv_bool(b",\"darkSystem\":", id.dark_system);
    s.push_bytes(b",\"deviceScale\":");
    s.write_f32_json(id.device_scale)?;
    s.kv_u64(b",\"presentedFrame\":", id.presented_frame);
    s.kv_bool(b",\"reducedMotion\":", id.reduced_motion);
    s.kv_str(b",\"runeVersion\":", &id.rune_version)?;
    s.kv_str(b",\"targetArch\":", &id.target_arch)?;
    s.kv_str(b",\"targetOs\":", &id.target_os)?;
    s.push_bytes(b",\"viewportPt\":[");
    s.write_f32_json(id.viewport_pt[0])?;
    s.push_byte(b',');
    s.write_f32_json(id.viewport_pt[1])?;
    s.push_bytes(b"],\"windowLabel\":");
    s.write_opt_str_json(id.window_label.as_deref())?;

    s.push_bytes(b"},\"observedEvents\":");
    write_array(
        s,
        &cap.observed_events,
        skip.has(SkipMask::OBSERVED_EVENTS),
        write_observed_event,
    )?;
    if s.is_overflowed() {
        return Ok(());
    }

    s.push_bytes(b",\"perfObservations\":");
    write_array(
        s,
        &cap.perf_observations,
        skip.has(SkipMask::PERF_OBSERVATIONS),
        write_perf_observation,
    )?;
    if s.is_overflowed() {
        return Ok(());
    }

    let p = &cap.privacy;
    s.kv_bool(
        b",\"privacy\":{\"dynamicKeysExcluded\":",
        p.dynamic_keys_excluded,
    );
    s.kv_bool(
        b",\"externalEffectsExcluded\":",
        p.external_effects_excluded,
    );
    s.kv_bool(b",\"imeTextEventsExcluded\":", p.ime_text_events_excluded);
    s.kv_str(b",\"mode\":", &p.mode)?;
    s.kv_u64(
        b",\"omitted\":{\"externalPayloads\":",
        p.omitted.external_payloads,
    );
    s.kv_u64(b",\"imeTextEvents\":", p.omitted.ime_text_events);
    s.kv_u64(b",\"keyEvents\":", p.omitted.key_events);
    s.kv_u64(b",\"secureEvents\":", p.omitted.secure_events);
    s.kv_u64(b",\"secureNodes\":", p.omitted.secure_nodes);
    s.kv_u64(b",\"unmarkedKeys\":", p.omitted.unmarked_keys);
    s.kv_bool(b"},\"rawTextExcluded\":", p.raw_text_excluded);
    s.kv_bool(b",\"secureInputExcluded\":", p.secure_input_excluded);

    s.kv_u64(b"},\"schemaVersion\":", u64::from(cap.schema_version));

    s.push_bytes(b",\"semantic\":{\"nodes\":");
    write_array(
        s,
        &cap.semantic.nodes,
        skip.has(SkipMask::SEMANTIC_NODES),
        write_semantic_node,
    )?;
    if s.is_overflowed() {
        return Ok(());
    }
    s.kv_u64(b",\"revision\":", cap.semantic.revision);

    s.push_bytes(b"},\"semanticDeltas\":");
    write_array(
        s,
        &cap.semantic_deltas,
        skip.has(SkipMask::SEMANTIC_DELTAS),
        write_semantic_delta,
    )?;
    if s.is_overflowed() {
        return Ok(());
    }

    s.push_bytes(b",\"surfaceCounts\":");
    match cap.surface_counts {
        Some(sc) => {
            s.kv_u64(b"{\"configures\":", sc.configures);
            s.kv_u64(b",\"occluded\":", sc.occluded);
            s.kv_u64(b",\"outdated\":", sc.outdated);
            s.kv_u64(b",\"presents\":", sc.presents);
            s.kv_u64(b",\"redraws\":", sc.redraws);
            s.kv_u64(b",\"skipped\":", sc.skipped);
            s.kv_u64(b",\"timeouts\":", sc.timeouts);
            s.kv_u64(b",\"unpaced\":", sc.unpaced);
            s.push_byte(b'}');
        }
        None => s.push_bytes(b"null"),
    }

    s.push_bytes(b",\"timelineElements\":");
    write_array(
        s,
        &cap.timeline_elements,
        skip.has(SkipMask::TIMELINE_ELEMENTS),
        write_timeline_element,
    )?;
    if s.is_overflowed() {
        return Ok(());
    }

    s.push_bytes(b",\"timelineFrames\":");
    write_array(
        s,
        &cap.timeline_frames,
        skip.has(SkipMask::TIMELINE_FRAMES),
        write_timeline_frame,
    )?;
    if s.is_overflowed() {
        return Ok(());
    }

    let tr = &cap.truncation;
    s.kv_u64(b",\"truncation\":{\"byteBudget\":", tr.byte_budget as u64);
    s.kv_u64(b",\"encodedBytes\":", tr.encoded_bytes as u64);
    s.push_bytes(b",\"reasons\":");
    write_array(s, &tr.reasons, false, |sink, r| {
        sink.write_str_json(r.as_str())
    })?;
    s.kv_bool(b",\"truncated\":", tr.truncated);

    s.push_bytes(b"},\"unsupportedFeatures\":");
    write_array(s, &cap.unsupported_features, false, write_unsupported)?;
    s.push_byte(b'}');
    Ok(())
}

pub(super) fn measure_item<T>(
    item: &T,
    write_item: impl FnOnce(&mut ByteCounter, &T) -> Result<(), CaptureError>,
) -> Result<usize, CaptureError> {
    let mut counter = ByteCounter::new(usize::MAX);
    write_item(&mut counter, item)?;
    Ok(counter.len)
}

/// Returns `Ok(Some(total_bytes))` when `cap` (with `skip` arrays emitted as `[]`) is `<= limit`,
/// or `Ok(None)` as soon as counting crosses `limit`.
pub(super) fn measure_total_capped(
    cap: &Runecap,
    skip: SkipMask,
    limit: usize,
) -> Result<Option<usize>, CaptureError> {
    let payload_limit = limit.saturating_sub(RUNECAP_HEADER_LEN);
    let mut counter = ByteCounter::new(payload_limit);
    write_runecap_json(&mut counter, cap, skip)?;
    if counter.is_overflowed() {
        return Ok(None);
    }
    let total = RUNECAP_HEADER_LEN.saturating_add(counter.len);
    Ok((total <= limit).then_some(total))
}

fn fixed_point_total(total_with_cur: usize, cur_encoded_bytes: usize) -> usize {
    let base = total_with_cur.saturating_sub(decimal_digits_u64(cur_encoded_bytes as u64));
    let mut est = base.saturating_add(1);
    for _ in 0..4 {
        let next = base.saturating_add(decimal_digits_u64(est as u64));
        if next == est {
            return est;
        }
        est = next;
    }
    est
}

pub(super) fn measure_fixed_point_unbounded(cap: &Runecap) -> Result<usize, CaptureError> {
    let mut counter = ByteCounter::new(usize::MAX);
    write_runecap_json(&mut counter, cap, SkipMask::NONE)?;
    Ok(fixed_point_total(
        RUNECAP_HEADER_LEN.saturating_add(counter.len),
        cap.truncation.encoded_bytes,
    ))
}

pub(super) fn try_measure_fixed_point(
    cap: &Runecap,
    budget: usize,
) -> Result<Option<usize>, CaptureError> {
    let Some(raw) = measure_total_capped(cap, SkipMask::NONE, budget.saturating_add(20))? else {
        return Ok(None);
    };
    let fp = fixed_point_total(raw, cap.truncation.encoded_bytes);
    Ok((fp <= budget).then_some(fp))
}
