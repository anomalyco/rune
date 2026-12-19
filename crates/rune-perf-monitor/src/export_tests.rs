use std::collections::BTreeMap;
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameCacheCounts, FrameOutcome, FrameStage, StageBoundary};

use super::*;

fn t(base: Instant, us: u64) -> Instant { base + Duration::from_micros(us) }

fn cache_counts(mh: u32, mm: u32, ph: u32, pm: u32) -> FrameCacheCounts {
    let mut c = FrameCacheCounts::default();
    (c.memo_hits, c.memo_misses, c.paint_hits, c.paint_misses) = (mh, mm, ph, pm);
    c
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Json { Null, Bool(bool), Num(f64, String), Str(String), Arr(Vec<Json>), Obj(BTreeMap<String, Json>) }

impl Json {
    pub(crate) fn as_obj(&self) -> &BTreeMap<String, Json> {
        match self { Self::Obj(m) => m, o => panic!("expected obj, got {o:?}") }
    }
    pub(crate) fn as_arr(&self) -> &[Json] {
        match self { Self::Arr(v) => v, o => panic!("expected arr, got {o:?}") }
    }
    pub(crate) fn as_str(&self) -> &str {
        match self { Self::Str(s) => s, o => panic!("expected str, got {o:?}") }
    }
    pub(crate) fn as_f64(&self) -> f64 {
        match self { Self::Num(n, _) => *n, o => panic!("expected num, got {o:?}") }
    }
    pub(crate) fn as_bool(&self) -> bool {
        match self { Self::Bool(b) => *b, o => panic!("expected bool, got {o:?}") }
    }
    fn as_raw_num(&self) -> &str {
        match self { Self::Num(_, raw) => raw, o => panic!("expected num, got {o:?}") }
    }
    pub(crate) fn get(&self, key: &str) -> &Json {
        self.as_obj().get(key).unwrap_or_else(|| panic!("missing JSON key {key:?}"))
    }
}

pub(crate) struct JsonParser<'a> { bytes: &'a [u8], pos: usize }

impl<'a> JsonParser<'a> {
    pub(crate) fn parse(input: &'a str) -> Result<Json, String> {
        let mut p = Self { bytes: input.as_bytes(), pos: 0 };
        p.skip_ws();
        let v = p.value()?;
        p.skip_ws();
        if p.pos != p.bytes.len() { return Err(format!("trailing bytes at {}", p.pos)); }
        Ok(v)
    }
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }
    fn peek(&self) -> Option<u8> { self.bytes.get(self.pos).copied() }
    fn expect(&mut self, b: u8) -> Result<(), String> {
        if self.peek() == Some(b) { self.pos += 1; Ok(()) }
        else { Err(format!("expected {:?} at {}", b as char, self.pos)) }
    }
    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek().ok_or("unexpected EOF")? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(Json::Str),
            b't' => self.lit(b"true", Json::Bool(true)),
            b'f' => self.lit(b"false", Json::Bool(false)),
            b'n' => self.lit(b"null", Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            other => Err(format!("unexpected 0x{other:02x} at {}", self.pos)),
        }
    }
    fn lit(&mut self, lit: &[u8], val: Json) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(lit) { self.pos += lit.len(); Ok(val) }
        else { Err(format!("invalid literal at {}", self.pos)) }
    }
    fn object(&mut self) -> Result<Json, String> {
        self.expect(b'{')?; self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') { self.pos += 1; return Ok(Json::Obj(map)); }
        loop {
            self.skip_ws();
            let k = self.string()?;
            self.skip_ws(); self.expect(b':')?;
            let v = self.value()?;
            if map.insert(k.clone(), v).is_some() { return Err(format!("duplicate key {k:?}")); }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => { self.pos += 1; return Ok(Json::Obj(map)); }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }
    fn array(&mut self) -> Result<Json, String> {
        self.expect(b'[')?; self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') { self.pos += 1; return Ok(Json::Arr(items)); }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => { self.pos += 1; return Ok(Json::Arr(items)); }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }
    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos]; self.pos += 1;
            match b {
                b'"' => return Ok(out),
                0x00..=0x1F => return Err(format!("unescaped ctrl 0x{b:02x} at {}", self.pos - 1)),
                b'\\' => {
                    let esc = self.bytes.get(self.pos).copied().ok_or("EOF in escape")?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'), b'\\' => out.push('\\'), b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'), b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'), b'r' => out.push('\r'), b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4).ok_or("short \\u")?).map_err(|e| e.to_string())?;
                            let code = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
                            self.pos += 4;
                            out.push(char::from_u32(code).ok_or("invalid scalar")?);
                        }
                        other => return Err(format!("invalid escape \\{}", other as char)),
                    }
                }
                _ => {
                    let s = self.pos - 1;
                    while self.pos < self.bytes.len() && !matches!(self.bytes[self.pos], b'"' | b'\\' | 0x00..=0x1F) {
                        self.pos += 1;
                    }
                    out.push_str(std::str::from_utf8(&self.bytes[s..self.pos]).map_err(|e| e.to_string())?);
                }
            }
        }
        Err("unterminated string".into())
    }
    fn number(&mut self) -> Result<Json, String> {
        let s = self.pos;
        if self.peek() == Some(b'-') { self.pos += 1; }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => while matches!(self.peek(), Some(b'0'..=b'9')) { self.pos += 1; },
            _ => return Err(format!("invalid number at {s}")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) { return Err("expected frac digit".into()); }
            while matches!(self.peek(), Some(b'0'..=b'9')) { self.pos += 1; }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) { self.pos += 1; }
            if !matches!(self.peek(), Some(b'0'..=b'9')) { return Err("expected exp digit".into()); }
            while matches!(self.peek(), Some(b'0'..=b'9')) { self.pos += 1; }
        }
        let raw = std::str::from_utf8(&self.bytes[s..self.pos]).map_err(|e| e.to_string())?;
        let val: f64 = raw.parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
        if !val.is_finite() { return Err(format!("non-finite {raw:?}")); }
        Ok(Json::Num(val, raw.to_string()))
    }
}

#[test]
fn lazy_export_ring_allocation_freeze_preservation_clear_and_release() {
    let mut disabled = WindowMonitor::new(MonitorConfig { export_capacity: 0, ..Default::default() }).unwrap();
    disabled.set_export_recording(true);
    assert!(!disabled.is_export_ring_allocated());

    let mut mon = WindowMonitor::new(MonitorConfig { export_capacity: 4, ..Default::default() }).unwrap();
    mon.set_visible(true);
    assert!(!mon.is_export_ring_allocated());
    let base = rune::time::now();

    mon.observe_encoded_parts(t(base, 0), 0, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    assert_eq!(mon.export_frame_count(), 0);

    mon.set_export_recording(true);
    assert!(mon.is_export_ring_allocated());
    for i in 1..=6u64 {
        mon.observe_encoded_parts(t(base, i * 1_000), i, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    }
    assert_eq!(mon.export_frame_count(), 4);
    let wrapped = JsonParser::parse(&mon.capture_export_at(t(base, 6_000), ExportMeta::default(), None, "off").to_json_string()).unwrap();
    assert_eq!(wrapped.get("frames").get("seqBase").as_f64(), 3.0);
    assert_eq!(wrapped.get("summary").get("ring").get("spanMs").as_f64(), 3.0);

    mon.set_export_recording(false);
    assert!(!mon.is_export_ring_allocated());

    // Preserved while Frozen; Clear on PreservedWhileFrozen transitions to Inactive.
    mon.set_export_recording(true);
    mon.observe_encoded_parts(t(base, 10_000), 10, FrameOutcome::Drawn, Some(6.0), Some(1.0), None, None);
    mon.control(Control::Freeze, t(base, 10_000));
    mon.set_export_recording(false);
    assert!(mon.is_export_ring_allocated());
    mon.observe_encoded_parts(t(base, 11_000), 11, FrameOutcome::Drawn, Some(9.0), Some(1.0), None, None);
    assert_eq!(mon.export_frame_count(), 1);
    mon.control(Control::Clear, t(base, 12_000));
    assert!(!mon.is_export_ring_allocated());

    // Resuming drops deferred ring when not cleared.
    mon.control(Control::Resume, t(base, 13_000));
    mon.set_export_recording(true);
    mon.observe_encoded_parts(t(base, 14_000), 14, FrameOutcome::Drawn, Some(6.0), Some(1.0), None, None);
    mon.control(Control::Freeze, t(base, 14_000));
    mon.set_export_recording(false);
    assert!(mon.is_export_ring_allocated());
    mon.control(Control::Resume, t(base, 15_000));
    assert!(!mon.is_export_ring_allocated());

    // release_export_ring drops unconditionally even while Frozen.
    mon.set_export_recording(true);
    mon.observe_encoded_parts(t(base, 16_000), 16, FrameOutcome::Drawn, Some(6.0), Some(1.0), None, None);
    mon.control(Control::Freeze, t(base, 16_000));
    mon.release_export_ring();
    assert!(!mon.is_export_ring_allocated());
}

#[test]
fn non_drawn_stalls_pacing_exclusion_and_zero_threshold() {
    let table = HostSpanTable::new(&["poll.work"]).unwrap();
    let s_poll = HostSpanId::new(0).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig { quiet_attempt_threshold_us: 500, ..Default::default() })
        .unwrap()
        .with_host_span_table(table);
    mon.set_visible(true);
    mon.set_export_recording(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    // 1. Quiet Unchanged (< 500 us work).
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 200), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 200), 1, FrameOutcome::Unchanged, Some(0.2), Some(0.0), None, None);

    // 2. Pacing-only Unchanged (2,000 us Present, only 100 us Redraw work) -> treated as QUIET!
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(base, 1_050), FrameStage::Present, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(base, 3_050), FrameStage::Present, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(base, 3_100), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(t(base, 3_100), 2, FrameOutcome::Unchanged, None, None, None, None);

    // 3. Slow Unchanged work stall (>= 500 us non-pacing) -> retained with workUs: null.
    mon.observe_stage_parts(t(base, 4_000), FrameStage::Redraw, StageBoundary::Begin, Some(3));
    mon.observe_stage_parts(t(base, 4_100), FrameStage::Runtime, StageBoundary::Begin, Some(3));
    spans.record_host_span_at(s_poll, t(base, 4_100), t(base, 4_800), || {});
    mon.observe_stage_parts(t(base, 4_900), FrameStage::Runtime, StageBoundary::End, Some(3));
    mon.observe_stage_parts(t(base, 5_000), FrameStage::Redraw, StageBoundary::End, Some(3));
    mon.observe_encoded_parts(t(base, 5_000), 3, FrameOutcome::Unchanged, Some(1.0), Some(0.0), None, None);

    assert!(mon.snapshot(t(base, 5_000)).latency().is_empty());
    assert_eq!(mon.export_frame_count(), 1);
    let json = JsonParser::parse(&mon.capture_export_at(t(base, 5_000), ExportMeta::default(), None, "idle").to_json_string()).unwrap();
    assert_eq!(json.get("summary").get("ring").get("omittedQuietAttempts").as_f64(), 2.0);
    let row = json.get("frames").get("rows").as_arr()[0].as_arr();
    assert_eq!(row[2].as_f64(), 1.0); // unchanged
    assert_eq!(row[3], Json::Null); // workUs: null

    // 4. quiet_attempt_threshold_us == 0 retains ALL non-drawn attempts including Skipped without stages.
    let mut keep_all = WindowMonitor::new(MonitorConfig { quiet_attempt_threshold_us: 0, ..Default::default() }).unwrap();
    keep_all.set_visible(true);
    keep_all.set_export_recording(true);
    keep_all.observe_encoded_parts(t(base, 0), 1, FrameOutcome::Skipped, None, None, None, None);
    assert_eq!(keep_all.export_frame_count(), 1);
}

#[test]
fn process_history_truly_lazy_dedup_epoch_alignment_and_frozen_clipping() {
    let mut hist = ProcessHistory::default();
    let base = rune::time::now();
    let mk = |secs: u64, rss: Option<u64>, fp: Option<u64>| {
        let mut usage = Usage::default();
        (usage.resident, usage.footprint, usage.private_commit) = (rss, fp, Some(500));
        MemorySample { at: base + Duration::from_secs(secs), usage, heap_live_bytes: None }
    };

    // Inactive by default: push() performs ZERO export ring allocations!
    let before = procwatch::alloc::thread_allocations();
    for s in 0..30u64 {
        hist.push(mk(s, Some(1000 + s), None));
    }
    assert_eq!(procwatch::alloc::thread_allocations(), before);
    assert!(!hist.is_export_history_allocated());
    assert_eq!(hist.samples().count(), 24);
    assert_eq!(hist.export_sample_count(), 0);

    // Enable recording -> lazily allocates, deduplicates, wraps at 240.
    hist.set_export_recording(true);
    assert!(hist.is_export_history_allocated());
    for s in 30..290u64 {
        hist.push(mk(s, Some(1000 + s), if s == 289 { Some(2000) } else { None }));
    }
    assert_eq!(hist.export_sample_count(), EXPORT_MEMORY_CAPACITY);
    hist.push(mk(289, Some(9999), Some(8888)));
    assert_eq!(hist.export_samples().last().unwrap().usage.resident, Some(9999));
    hist.push(mk(100, Some(1), Some(1))); // out-of-order ignored
    assert_eq!(hist.export_samples().last().unwrap().usage.resident, Some(9999));
    assert_eq!(hist.export_samples().next().unwrap().usage.resident, Some(1050)); // 290 - 240

    // clear() empties retained samples while keeping export recording active.
    hist.clear();
    assert!(hist.is_export_history_allocated());
    assert_eq!(hist.export_sample_count(), 0);

    // release_export_history() moves back to Inactive; subsequent push() does NOT re-allocate!
    hist.release_export_history();
    assert!(!hist.is_export_history_allocated());
    hist.push(mk(300, Some(1234), None));
    assert!(!hist.is_export_history_allocated());

    // Shared monitor.epoch() (including negative pre-epoch sample!) + frozen_at clipping.
    let mut mem = ProcessHistory::default();
    mem.set_export_recording(true);
    mem.push(mk(0, Some(100 << 20), None)); // 5s BEFORE monitor epoch!
    mem.push(mk(5, Some(105 << 20), None)); // at monitor epoch (0 ms)
    mem.push(mk(8, Some(108 << 20), None)); // at freeze (3,000 ms)
    mem.push(mk(12, Some(999 << 20), None)); // AFTER freeze -> MUST be clipped!
    mem.record_rest_reclaim(base + Duration::from_secs(12), 999 << 20, 500 << 20); // post-freeze -> clipped!

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    mon.observe_encoded_parts(base + Duration::from_secs(5), 1, FrameOutcome::Drawn, Some(1.0), Some(0.0), None, None);
    mon.control(Control::Freeze, base + Duration::from_secs(8));

    let j = JsonParser::parse(&mon.capture_export_at(base + Duration::from_secs(20), ExportMeta::default(), Some(&mem), "active").to_json_string()).unwrap();
    let rows = j.get("memory").get("rows").as_arr();
    assert_eq!(rows.len(), 3, "post-freeze sample must be excluded");
    assert_eq!(rows[0].as_arr()[0].as_f64(), -5_000.0); // pre-epoch negative ms!
    assert_eq!(rows[1].as_arr()[0].as_f64(), 0.0);
    assert_eq!(rows[2].as_arr()[0].as_f64(), 3_000.0);
    assert_eq!(j.get("memory").get("lastRestReclaim"), &Json::Null);
    let slope = j.get("memory").get("slopeRssBytesPerSec").as_f64();
    assert!((slope - (1u64 << 20) as f64).abs() < 2.0, "slope must exclude post-freeze spike: {slope}");
}

#[test]
fn held_peak_pinned_behind_16_older_larger_breaches_with_host_spans_preserved() {
    let table = HostSpanTable::new(&["peak.span"]).unwrap();
    let s_peak = HostSpanId::new(0).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        peak_hold: Duration::from_millis(500),
        export_capacity: 64,
        ..Default::default()
    })
    .unwrap()
    .with_host_span_table(table);
    mon.set_visible(true);
    mon.set_export_recording(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    // 16 older huge breaches (20..35 ms) at t=0..16 ms.
    for i in 0..16u64 {
        let at = base + Duration::from_millis(i);
        mon.observe_encoded_parts(at, i, FrameOutcome::Drawn, Some(20.0 + i as f64), Some(0.0), None, None);
    }
    // After peak_hold expires (t = 2,000 ms), record a smaller active heldPeak (8 ms) with host span.
    let p_at = base + Duration::from_millis(2_000);
    mon.observe_stage_parts(p_at, FrameStage::Redraw, StageBoundary::Begin, Some(100));
    mon.observe_stage_parts(p_at, FrameStage::Runtime, StageBoundary::Begin, Some(100));
    spans.record_host_span_at(s_peak, p_at + Duration::from_micros(100), p_at + Duration::from_micros(900), || {});
    mon.observe_stage_parts(p_at + Duration::from_millis(1), FrameStage::Runtime, StageBoundary::End, Some(100));
    mon.observe_stage_parts(p_at + Duration::from_millis(1), FrameStage::Redraw, StageBoundary::End, Some(100));
    mon.observe_encoded_parts(p_at + Duration::from_millis(1), 100, FrameOutcome::Drawn, Some(8.0), Some(0.0), None, None);

    // Push 80 calm frames so seq=100 is EVICTED from the 64-entry ExportRing while still heldPeak!
    for j in 1..=80u64 {
        let at = p_at + Duration::from_millis(2 + j);
        mon.observe_encoded_parts(at, 100 + j, FrameOutcome::Drawn, Some(1.0), Some(0.0), None, None);
    }

    let j = JsonParser::parse(&mon.capture_export_at(p_at + Duration::from_millis(100), ExportMeta::default(), None, "off").to_json_string()).unwrap();
    let spikes = j.get("spikes").as_arr();
    assert_eq!(spikes.len(), 16);
    let peak_entry = spikes.iter().find(|s| s.get("seq").as_f64() == 100.0).expect("active heldPeak must be pinned");
    assert_eq!(peak_entry.get("hostSpansMs").get("runtime/peak.span").as_f64(), 0.8);
}

#[test]
fn json_export_escaping_f32_year_9999_nullability_and_dictionaries() {
    let table = HostSpanTable::new(&["span\"quote\\slash\n\t\x08\x0c\x01", "steady"]).unwrap();
    let (s_esc, s_steady) = (HostSpanId::new(0).unwrap(), HostSpanId::new(1).unwrap());

    let mut mon = WindowMonitor::new(MonitorConfig {
        work_budget: Duration::from_millis(5),
        minimum_samples: 2,
        export_capacity: 64,
        ..Default::default()
    })
    .unwrap()
    .with_host_span_table(table);
    mon.set_visible(true);
    mon.set_export_recording(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(10));
    mon.observe_stage_parts(t(base, 100), FrameStage::Runtime, StageBoundary::Begin, Some(10));
    spans.note_poll_pass();
    spans.record_host_span_at(s_steady, t(base, 100), t(base, 600), || {});
    spans.record_system_sample("sys_calm", Duration::from_micros(300));
    mon.observe_stage_parts(t(base, 900), FrameStage::Runtime, StageBoundary::End, Some(10));
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::End, Some(10));
    mon.record_cache(0, CacheCounts::new(40, 10));
    mon.observe_encoded_parts(t(base, 1_000), 10, FrameOutcome::Drawn, Some(1.0), Some(0.5), Some(Duration::from_millis(4)), Some(cache_counts(90, 10, 80, 20)));

    mon.observe_stage_parts(t(base, 20_000), FrameStage::Redraw, StageBoundary::Begin, Some(11));
    mon.observe_stage_parts(t(base, 20_000), FrameStage::Runtime, StageBoundary::Begin, Some(11));
    spans.record_host_span_at(s_esc, t(base, 20_500), t(base, 24_500), || {});
    spans.record_system_sample("sys\"spike", Duration::from_micros(3_800));
    mon.observe_stage_parts(t(base, 25_000), FrameStage::Runtime, StageBoundary::End, Some(11));
    mon.observe_stage_parts(t(base, 26_000), FrameStage::Redraw, StageBoundary::End, Some(11));
    mon.observe_encoded_parts(t(base, 26_000), 11, FrameOutcome::Drawn, Some(5.0), Some(2.5), Some(Duration::from_millis(12)), None);

    // Frame 12: no Redraw -> stages, hostSpans, allocB, allocN, omittedHostUs, rtUninstrUs, topSys, topSysUs all null!
    mon.observe_encoded_parts(t(base, 40_000), 12, FrameOutcome::Drawn, Some(4.0), Some(2.0), None, None);

    let mut hist = ProcessHistory::default();
    hist.set_export_recording(true);
    let mut u0 = Usage::default();
    (u0.resident, u0.footprint) = (Some(100 << 20), Some(80 << 20));
    hist.push(MemorySample { at: t(base, 1_000), usage: u0, heap_live_bytes: Some(4096) });

    let meta = ExportMeta {
        app: "app\"test\\\r\n\x00",
        display_hz: Some(59.94f32),
        scale_factor: f32::INFINITY,
        exported_at_ms: Some(1_796_474_096_789), // 2026-12-05T12:34:56.789Z
        viewport: [1920, 1080],
        ..Default::default()
    };
    let raw = mon.capture_export_at(t(base, 40_000), meta, Some(&hist), "active").to_json_string();
    assert!(!raw.contains("NaN") && !raw.contains("inf") && !raw.contains("Inf"));

    let parsed = JsonParser::parse(&raw).expect("valid RFC 8259 JSON");
    assert_eq!(parsed.get("schema").as_str(), EXPORT_SCHEMA_VERSION);
    assert_eq!(parsed.get("exportedAt").as_str(), "2026-12-05T12:34:56.789Z");
    assert_eq!(parsed.get("meta").get("app").as_str(), "app\"test\\\r\n\x00");
    assert_eq!(parsed.get("meta").get("displayHz").as_raw_num(), "59.94");
    assert_eq!(parsed.get("meta").get("scaleFactor"), &Json::Null);

    let stages_dict = parsed.get("dictionaries").get("stages").as_arr();
    assert_eq!(stages_dict.len(), EXPORT_STAGE_COUNT);
    assert_eq!(stages_dict[EXPORT_STAGE_COUNT - 1].as_str(), "other");

    let row12 = parsed.get("frames").get("rows").as_arr()[2].as_arr();
    assert_eq!(row12[8], Json::Null); // allocB
    assert_eq!(row12[9], Json::Null); // allocN
    assert_eq!(row12[10], Json::Null); // stages
    assert_eq!(row12[11], Json::Null); // hostSpans
    assert_eq!(row12[12], Json::Null); // omittedHostUs
    assert_eq!(row12[13], Json::Null); // rtUninstrUs
    assert_eq!(row12[14], Json::Null); // topSys
    assert_eq!(row12[15], Json::Null); // topSysUs

    let spikes = parsed.get("spikes").as_arr();
    assert_eq!(spikes.len(), 2);
    assert_eq!(spikes[0].get("uninstrumentedRuntimeMs").as_f64(), 1.0);
    assert_eq!(spikes[1].get("allocBytes"), &Json::Null);
    assert_eq!(spikes[1].get("allocCount"), &Json::Null);
    assert_eq!(parsed.get("memory").get("primary").as_str(), "footprint");

    // Calendar edge dates + year > 9999 -> null.
    for (ms, expected) in [
        (Some(0u64), Some("1970-01-01T00:00:00.000Z")),
        (Some(951_782_400_000), Some("2000-02-29T00:00:00.000Z")),
        (Some(1_709_251_199_999), Some("2024-02-29T23:59:59.999Z")),
        (Some(4_107_542_400_000), Some("2100-03-01T00:00:00.000Z")),
        (Some(253_402_300_800_000), None), // 10000-01-01T00:00:00.000Z -> null
        (Some(u64::MAX), None),
        (None, None),
    ] {
        let m = ExportMeta { exported_at_ms: ms, display_hz: Some(f32::NAN), ..Default::default() };
        let j = JsonParser::parse(&mon.capture_export_at(t(base, 40_000), m, None, "off").to_json_string()).unwrap();
        match expected {
            Some(s) => assert_eq!(j.get("exportedAt").as_str(), s),
            None => assert_eq!(j.get("exportedAt"), &Json::Null),
        }
        assert_eq!(j.get("meta").get("displayHz"), &Json::Null);
    }
}

#[test]
fn memory_breakdown_omitted_when_empty_and_deduped_sorted_escaped_when_set() {
    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let now = rune::time::now();
    let mut empty = mon.capture_export_at(now, ExportMeta::default(), None, "off");
    empty.set_memory_breakdown(std::iter::empty());
    assert!(empty.memory_breakdown().is_empty());
    let empty_json = JsonParser::parse(&empty.to_json_string()).unwrap();
    assert!(
        !empty_json.get("memory").as_obj().contains_key("breakdown"),
        "empty breakdown must be omitted for backwards compatibility"
    );

    let populated = empty.with_memory_breakdown([
        ("pages", 2_048),
        ("transcripts", 1_024),
        ("alpha", 2_048),
        ("pages", 4_096),
        ("esc\"key\\line\n", 512),
    ]);
    assert_eq!(
        populated.memory_breakdown(),
        &[
            ("pages", 4_096),
            ("alpha", 2_048),
            ("transcripts", 1_024),
            ("esc\"key\\line\n", 512),
        ]
    );
    let raw = populated.to_json_string();
    let p_pages = raw.find("\"pages\": 4096").unwrap();
    let p_alpha = raw.find("\"alpha\": 2048").unwrap();
    let p_tx = raw.find("\"transcripts\": 1024").unwrap();
    assert!(p_pages < p_alpha && p_alpha < p_tx, "serialized largest first");

    let parsed = JsonParser::parse(&raw).expect("valid RFC 8259 JSON without duplicate keys");
    let bd = parsed.get("memory").get("breakdown");
    assert_eq!(bd.get("pages").as_f64(), 4_096.0);
    assert_eq!(bd.get("alpha").as_f64(), 2_048.0);
    assert_eq!(bd.get("transcripts").as_f64(), 1_024.0);
    assert_eq!(bd.get("esc\"key\\line\n").as_f64(), 512.0);
}

#[test]
fn memory_breakdown_captures_positive_procwatch_gauges_and_merges_app_rows() {
    static TEST_GAUGE: procwatch::Gauge = procwatch::Gauge::new("test.perf_monitor.cache");
    static ZERO_GAUGE: procwatch::Gauge = procwatch::Gauge::new("test.perf_monitor.zero");

    ZERO_GAUGE.set(0);
    let mut lease = procwatch::Lease::empty(&TEST_GAUGE);
    lease.set(16_384);

    let snap = gauge_breakdown();
    assert!(snap.contains(&("test.perf_monitor.cache", 16_384)));
    assert!(!snap.iter().any(|(k, _)| *k == "test.perf_monitor.zero"));

    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let exp = mon
        .capture_export_at(rune::time::now(), ExportMeta::default(), None, "active")
        .with_memory_breakdown([("transcripts", 32_768)])
        .with_procwatch_gauges();
    let parsed = JsonParser::parse(&exp.to_json_string()).unwrap();
    let bd = parsed.get("memory").get("breakdown");
    assert_eq!(bd.get("transcripts").as_f64(), 32_768.0);
    assert_eq!(bd.get("test.perf_monitor.cache").as_f64(), 16_384.0);
    assert!(!bd.as_obj().contains_key("test.perf_monitor.zero"));

    drop(lease);
    assert!(!gauge_breakdown().iter().any(|(k, _)| *k == "test.perf_monitor.cache"));

    // Refreshing with `with_procwatch_gauges()` removes gauges that dropped to 0 while keeping
    // caller-supplied manual rows intact.
    let refreshed = exp.with_procwatch_gauges();
    let refreshed_json = JsonParser::parse(&refreshed.to_json_string()).unwrap();
    let rbd = refreshed_json.get("memory").get("breakdown");
    assert_eq!(rbd.get("transcripts").as_f64(), 32_768.0);
    assert!(!rbd.as_obj().contains_key("test.perf_monitor.cache"));
}

#[test]
fn gauge_breakdown_sums_duplicate_static_names_without_duplicate_json_keys() {
    static DUP_A: procwatch::Gauge = procwatch::Gauge::heap("test.perf_monitor.dup");
    static DUP_B: procwatch::Gauge = procwatch::Gauge::heap("test.perf_monitor.dup");

    let _la = DUP_A.track(1_500);
    let _lb = DUP_B.track(2_500);

    let snap = gauge_breakdown();
    let matches: Vec<u64> = snap.iter().filter(|(k, _)| *k == "test.perf_monitor.dup").map(|(_, v)| *v).collect();
    assert_eq!(matches, vec![4_000]);

    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let raw = mon.capture_export_at(rune::time::now(), ExportMeta::default(), None, "active").to_json_string();
    let parsed = JsonParser::parse(&raw).expect("duplicate gauge names summed into single JSON key");
    assert_eq!(parsed.get("memory").get("breakdown").get("test.perf_monitor.dup").as_f64(), 4_000.0);
}

#[test]
fn frozen_capture_exports_gauge_breakdown_from_freeze_instant() {
    static FROZEN_G: procwatch::Gauge = procwatch::Gauge::heap("test.perf_monitor.frozen");

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();

    let mut lease = procwatch::Lease::empty(&FROZEN_G);
    lease.set(8_192);
    mon.control(Control::Freeze, base);

    // Mutate and drop gauge AFTER freeze; exported capture must reflect the freeze-time snapshot.
    lease.set(65_536);
    drop(lease);

    let frozen_exp = mon.capture_export_at(base + Duration::from_secs(5), ExportMeta::default(), None, "active");
    let parsed = JsonParser::parse(&frozen_exp.to_json_string()).unwrap();
    assert_eq!(parsed.get("memory").get("breakdown").get("test.perf_monitor.frozen").as_f64(), 8_192.0);

    // Resuming returns to live gauge reads (now dropped to 0).
    mon.control(Control::Resume, base + Duration::from_secs(6));
    let live_exp = mon.capture_export_at(base + Duration::from_secs(7), ExportMeta::default(), None, "active");
    assert!(!live_exp.memory_breakdown().iter().any(|(k, _)| *k == "test.perf_monitor.frozen"));
}

#[test]
fn memory_export_includes_trailing_anon_rss_column_some_and_null() {
    let base = rune::time::now();
    let mut mem = ProcessHistory::default();
    mem.set_export_recording(true);

    let mut with_anon = procwatch::Usage::default();
    with_anon.resident = Some(128 << 20);
    with_anon.anonymous_resident = Some(64 << 20);
    mem.push(MemorySample { at: base, usage: with_anon, heap_live_bytes: Some(12 << 20) });

    let mut without_anon = procwatch::Usage::default();
    without_anon.resident = Some(130 << 20);
    without_anon.footprint = Some(90 << 20);
    without_anon.anonymous_resident = None;
    mem.push(MemorySample {
        at: base + Duration::from_secs(1),
        usage: without_anon,
        heap_live_bytes: None,
    });

    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let raw = mon
        .capture_export_at(base + Duration::from_secs(2), ExportMeta::default(), Some(&mem), "active")
        .to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid export json");
    let mem_obj = parsed.get("memory");
    let cols: Vec<&str> = mem_obj.get("cols").as_arr().iter().map(Json::as_str).collect();
    assert_eq!(
        cols,
        vec!["atMs", "rss", "footprint", "commit", "heapLive", "rssPeak", "footprintPeak", "anonRss"]
    );
    let rows = mem_obj.get("rows").as_arr();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].as_arr().len(), cols.len());
    assert_eq!(rows[0].as_arr()[7].as_f64(), (64u64 << 20) as f64);
    assert_eq!(rows[1].as_arr().len(), cols.len());
    assert_eq!(rows[1].as_arr()[7], Json::Null);
    assert_eq!(mem_obj.get("primary").as_str(), "footprint");
}

#[test]
fn memory_export_primary_matches_platform_semantics() {
    use crate::export::primary_memory_col as col;
    assert_eq!((col(true, false, false), col(true, true, false), col(true, false, true), col(true, true, true)), ("footprint", "footprint", "footprint", "footprint"));
    assert_eq!((col(false, true, true), col(false, true, false), col(false, false, true), col(false, false, false)), ("anonRss", "rss", "rss", "rss"));
    let (base, mon) = (rune::time::now(), WindowMonitor::new(MonitorConfig::default()).unwrap());
    let run = |anon| {
        let (mut mem, mut u) = (ProcessHistory::default(), Usage::default());
        mem.set_export_recording(true);
        (u.resident, u.anonymous_resident) = (Some(256 << 20), anon);
        mem.push(MemorySample { at: base, usage: u, heap_live_bytes: None });
        JsonParser::parse(&mon.capture_export_at(base, ExportMeta::default(), Some(&mem), "active").to_json_string()).unwrap()
    };
    let m = run(Some(80 << 20));
    assert_eq!((m.get("memory").get("primary").as_str(), run(None).get("memory").get("primary").as_str()), (if cfg!(target_os = "windows") { "anonRss" } else { "rss" }, "rss"));
    assert_eq!(m.get("memory").get("rows").as_arr()[0].as_arr()[1].as_f64(), (256u64 << 20) as f64);
}

#[test]
fn export_residency_stays_separate_from_heap_breakdown_and_os_rows() {
    let base = rune::time::now();
    let mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let mut snap = rune::render::WindowResidency::new(3, 99);
    snap.owner_mut(rune::render::ResourceOwner::LayerSurfaces).add_evictable(8 << 20, 0, 2);
    snap.owner_mut(rune::render::ResourceOwner::CpuGlyphAtlas).add_pinned(512 << 10, 256 << 10, 1);

    let export = mon
        .capture_export_at(base, ExportMeta::default(), None, "idle")
        .with_memory_breakdown([("app.transcripts", 1 << 20)])
        .with_residency(snap);
    assert_eq!(export.residency(), Some(snap));

    let raw = export.to_json_string();
    let parsed = JsonParser::parse(&raw).expect("valid residency export json");
    let mem_obj = parsed.get("memory");
    // Breakdown holds heap entries only; GPU logical bytes are never summed into it.
    let breakdown = mem_obj.get("breakdown");
    assert_eq!(breakdown.get("app.transcripts").as_f64(), (1u64 << 20) as f64);

    let res = mem_obj.get("residency");
    assert_eq!(res.get("deviceEpoch").as_f64(), 3.0);
    assert_eq!(res.get("windowId").as_f64(), 99.0);
    assert_eq!(res.get("gpuLogical").get("allocated").as_f64(), (8u64 << 20) as f64);
    assert_eq!(res.get("gpuLogical").get("evictable").as_f64(), (8u64 << 20) as f64);
    assert_eq!(res.get("cpuHeap").get("allocated").as_f64(), (512u64 << 10) as f64);
    assert_eq!(
        res.get("owners").get("layer_surfaces").get("domain").as_str(),
        "gpu_logical"
    );
    assert_eq!(
        res.get("owners").get("cpu_glyph_atlas").get("domain").as_str(),
        "cpu_heap"
    );
}

#[test]
fn export_frame_packing_geometric_ring_growth_hidden_release_and_monitor_gauge_drop() {
    use crate::export_ring::ExportFrameParts;

    assert!(std::mem::size_of::<ExportFrame>() <= 184);

    // 1. Packed ExportFrame round-trips all 21 24-bit stages (including 2s and max 16.78s),
    //    8 packed host spans, top_system index, and scalars without setting SATURATED.
    let mut stages = [0u32; EXPORT_STAGE_COUNT];
    for (i, slot) in stages.iter_mut().enumerate() {
        *slot = match i {
            0 => 0,
            1 => 1,
            2 => 2_000_000, // 2.0 s: lossless in 24-bit stage slots
            3 => 0xAB_CDEF,
            20 => 0x00FF_FFFF, // 16.777 s exact max
            n => (n as u32) * 1_337,
        };
    }
    let mut spans = [HostSpanEntry::default(); EXPORT_TOP_SPANS];
    for (i, slot) in spans.iter_mut().enumerate() {
        *slot = HostSpanEntry {
            stage_idx: (i as u8 + 10).min((EXPORT_STAGE_COUNT - 1) as u8),
            span_id: (i as u8 * 2).min(15),
            us: if i == 7 { (1 << 23) - 1 } else { (i as u32 + 1) * 10_000 },
        };
    }
    let frame = ExportFrame::from_parts(ExportFrameParts {
        seq: 42,
        at_us: 123_456_789,
        outcome: FrameOutcome::Drawn,
        work_us: Some(4_567),
        pacing_us: 1_234,
        input_to_frame_us: Some(9_876),
        poll_count: 3,
        flags: EXPORT_FLAG_STAGE_VALID | EXPORT_FLAG_HOST_VALID | EXPORT_FLAG_HAS_ALLOC,
        ui_alloc_bytes: 262_144,
        ui_alloc_count: 17,
        ui_net_alloc_bytes: 65_536,
        stages_us: stages,
        host_spans: spans,
        host_span_len: EXPORT_TOP_SPANS as u8,
        omitted_host_us: 555,
        runtime_uninstrumented_us: 777,
        top_system_idx: 1,
        top_system_us: 888,
        gpu_us: Some(1_420),
        draw_calls: 37,
        render_passes: 3,
        damage_pct: Some(28),
        exec_path: crate::FrameExecPath::Commit,
        whole_why_idx: 0,
        paint_passes: 1,
        pacing_code: crate::FramePacingCode::Tick,
        present_wait_us: Some(120),
        present_dt_us: Some(16_667),
        target_lag_us: Some(-250),
    });
    assert!(!frame.is_saturated());
    assert_eq!(frame.stages_us(), stages);
    for (i, &expected) in stages.iter().enumerate() {
        assert_eq!(frame.stage_us(i), expected, "stage {i} mismatch");
    }
    assert_eq!(frame.host_spans_iter().collect::<Vec<_>>(), spans);
    assert_eq!(frame.work_us(), Some(4_567));
    assert_eq!(frame.pacing_us(), 1_234);
    assert_eq!(frame.input_to_frame_us(), Some(9_876));
    assert_eq!(frame.ui_alloc_bytes(), 262_144);
    assert_eq!(frame.ui_alloc_count, 17);
    assert_eq!(frame.ui_net_alloc_bytes(), 65_536);
    assert_eq!(frame.omitted_host_us(), 555);
    assert_eq!(frame.runtime_uninstrumented_us(), 777);
    assert_eq!(frame.top_system_from(&["sys.render"]), Some("sys.render"));
    assert_eq!(frame.top_system_us(), 888);

    // Saturation sets EXPORT_FLAG_SATURATED and never collides with the u32::MAX None sentinel.
    let mut over_stages = [0u32; EXPORT_STAGE_COUNT];
    over_stages[4] = 20_000_000;
    let mut over_spans = [HostSpanEntry::default(); EXPORT_TOP_SPANS];
    over_spans[0] = HostSpanEntry { stage_idx: 3, span_id: 1, us: 10_000_000 };
    let sat_frame = ExportFrame::from_parts(ExportFrameParts {
        seq: 43,
        at_us: 0,
        outcome: FrameOutcome::Drawn,
        work_us: Some(u32::MAX),
        pacing_us: 0,
        input_to_frame_us: Some(u32::MAX),
        poll_count: 0,
        flags: EXPORT_FLAG_STAGE_VALID | EXPORT_FLAG_HOST_VALID | EXPORT_FLAG_HAS_ALLOC,
        ui_alloc_bytes: u64::from(u32::MAX) + 1,
        ui_alloc_count: 1,
        ui_net_alloc_bytes: -12_345,
        stages_us: over_stages,
        host_spans: over_spans,
        host_span_len: 1,
        omitted_host_us: 0,
        runtime_uninstrumented_us: 0,
        top_system_idx: 0,
        top_system_us: 0,
        gpu_us: Some(20_000_000),
        draw_calls: 0,
        render_passes: 0,
        damage_pct: None,
        exec_path: crate::FrameExecPath::Unknown,
        whole_why_idx: 0,
        paint_passes: 1,
        pacing_code: crate::FramePacingCode::Unknown,
        present_wait_us: None,
        present_dt_us: None,
        target_lag_us: None,
    });
    assert!(sat_frame.is_saturated());
    assert_eq!(sat_frame.stage_us(4), 0x00FF_FFFF);
    assert_eq!(sat_frame.work_us(), Some(u32::MAX - 1));
    assert_eq!(sat_frame.input_to_frame_us(), Some(u32::MAX - 1));
    assert_eq!(sat_frame.ui_alloc_bytes(), u64::from(u32::MAX));
    assert_eq!(sat_frame.host_spans_iter().next().unwrap().us, (1 << 23) - 1);

    // 2. Hidden monitor + Dormant empty ring holds zero extra bytes until shown or first record.
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    let hidden_bytes = mon.retained_bytes();
    assert!(hidden_bytes <= 5_000, "hidden monitor should be ~4.7 KiB, got {hidden_bytes}");
    mon.set_export_recording(true);
    assert!(!mon.is_export_ring_allocated(), "enabling while hidden starts Dormant (0 B)");
    assert_eq!(mon.retained_bytes(), hidden_bytes);

    mon.set_visible(true);
    assert!(mon.is_export_ring_allocated());
    assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 64);
    let initial_visible_bytes = mon.retained_bytes();
    assert!(
        initial_visible_bytes < 220 * 1024,
        "compact visible monitor with geometric ExportRing must stay well below old 871 KiB, got {initial_visible_bytes}"
    );
    let empty_ring_bytes = mon.export_ring_ref().unwrap().retained_bytes();

    // Hiding an EMPTY ring releases its heap storage into Dormant; showing re-materializes at 64.
    mon.set_visible(false);
    assert!(!mon.is_export_ring_allocated(), "hiding an empty ring releases capacity");
    assert_eq!(initial_visible_bytes - mon.retained_bytes(), empty_ring_bytes);
    mon.set_visible(true);
    assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 64);

    // 3. Recorded frames + top_system are PRESERVED across hide -> show -> export!
    let base = rune::time::now();
    let table = HostSpanTable::new(&["work"]).unwrap();
    mon.set_host_span_table(table);
    let spans_h = mon.host_spans();
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    spans_h.record_system_sample("sys.kept", Duration::from_micros(420));
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 1_000), 1, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);

    mon.set_visible(false);
    assert!(mon.is_export_ring_allocated(), "hiding must preserve recorded live frames");
    assert_eq!(mon.export_frame_count(), 1);
    mon.set_visible(true);
    assert_eq!(mon.export_frame_count(), 1);
    let kept_json = JsonParser::parse(
        &mon.capture_export_at(t(base, 2_000), ExportMeta::default(), None, "off").to_json_string(),
    )
    .unwrap();
    assert_eq!(kept_json.get("frames").get("rows").as_arr().len(), 1);
    assert_eq!(kept_json.get("frames").get("rows").as_arr()[0].as_arr()[14].as_str(), "sys.kept");

    // 4. Frozen -> Resume while hidden drops an empty ring to Dormant and preserves non-empty frames.
    mon.control(Control::Clear, t(base, 3_000));
    mon.control(Control::Freeze, t(base, 3_100));
    mon.set_visible(false);
    assert!(mon.is_export_ring_allocated(), "frozen ring stays allocated while hidden");
    mon.control(Control::Resume, t(base, 3_200));
    assert!(!mon.is_export_ring_allocated(), "resuming empty ring while hidden drops to Dormant");

    // 5. Armed trigger freeze on frame 65 (64 -> 128 growth) syncs gauge BEFORE enter_frozen().
    mon.set_visible(true);
    mon.control(Control::Arm, t(base, 10_000));
    for seq in 10..74u64 {
        mon.observe_encoded_parts(t(base, 10_000 + seq * 1_000), seq, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    }
    assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 64);
    let bytes_at_64 = mon.retained_bytes();
    // 65th frame grows ExportRing 64 -> 128 AND triggers ArmedTrigger freeze!
    mon.observe_encoded_parts(t(base, 90_000), 74, FrameOutcome::Drawn, Some(12.0), Some(1.0), None, None);
    assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 128);
    assert_eq!(mon.snapshot(t(base, 90_000)).capture(), Capture::Frozen);
    if procwatch::gauges_enabled() {
        let expected_min_frozen = bytes_at_64 + 64 * std::mem::size_of::<ExportFrame>();
        let frozen_exp = mon.capture_export_at(t(base, 95_000), ExportMeta::default(), None, "active");
        let monitor_gauge = frozen_exp
            .memory_breakdown()
            .iter()
            .find(|&&(k, _)| k == "rune.perf.monitor")
            .map(|&(_, v)| v as usize)
            .unwrap_or(0);
        assert!(
            monitor_gauge >= expected_min_frozen,
            "frozen rune.perf.monitor ({monitor_gauge}) must include trigger-frame 64->128 growth (>= {expected_min_frozen})"
        );
    }
}

#[test]
fn export_ring_geometric_growth_and_wraparound_preserves_fifo_order() {
    let mut mon = WindowMonitor::new(MonitorConfig {
        export_capacity: 150,
        ..Default::default()
    })
    .unwrap();
    mon.set_visible(true);
    mon.set_export_recording(true);
    assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 64);

    let base = rune::time::now();
    for seq in 0..200u64 {
        mon.observe_encoded_parts(
            t(base, seq * 1_000),
            seq,
            FrameOutcome::Drawn,
            Some(1.0),
            Some(0.5),
            None,
            None,
        );
        match seq {
            63 => assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 64),
            64 => assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 128),
            127 => assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 128),
            128 => assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 150),
            _ => {}
        }
    }
    assert_eq!(mon.export_ring_ref().unwrap().allocated_capacity(), 150);
    assert_eq!(mon.export_frame_count(), 150);

    let parsed = JsonParser::parse(
        &mon.capture_export_at(t(base, 200_000), ExportMeta::default(), None, "off").to_json_string(),
    )
    .unwrap();
    let frames_obj = parsed.get("frames");
    assert_eq!(frames_obj.get("seqBase").as_f64(), 50.0);
    let rows = frames_obj.get("rows").as_arr();
    assert_eq!(rows.len(), 150);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.as_arr()[0].as_f64(), i as f64, "wrap-around FIFO order broken at row {i}");
    }
}

#[test]
fn fast_paths_pacing_drain_round_trips_and_resets_only_on_counter_regression() {
    use rune::{FrameFastPaths, FrameObservation, RemountBlockerCounts, RemountFastPathSnapshot};
    use rune_present::PacingFastPathSnapshot;

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
    mon.set_visible(true);
    let base = rune::time::now();
    let rem = RemountFastPathSnapshot::new(1, 0, RemountBlockerCounts::default());

    let mut p0 = PacingFastPathSnapshot::new().with_producer(1);
    (p0.hw_period_us, p0.effective_period_us, p0.drain_floor_us, p0.drain_plateau_us) = (8_333, 8_333, 16_666, 16_666);
    (p0.drain_probes_improved, p0.drain_probes_unchanged) = (1, 2);
    let fp0 = FrameFastPaths::new(1, 0, rem, None).with_pacing(Some(p0));
    mon.observe(FrameObservation::FastPaths(&fp0));

    // Gauge drop (`drain_plateau_us` 16_666 -> 0) stays in the same interval (`intervalResets == 0`).
    let mut p1 = p0;
    (p1.drain_plateau_us, p1.drain_last_pre_skip_lag_us, p1.drain_last_post_skip_lag_us) = (0, 25_000, 16_666);
    (p1.drain_probes_improved, p1.drain_floor_latches) = (3, 1);
    let fp1 = FrameFastPaths::new(1, 1, rem, None).with_pacing(Some(p1));
    mon.observe(FrameObservation::FastPaths(&fp1));

    let j1 = JsonParser::parse(&mon.capture_export_at(t(base, 1_000), ExportMeta::default(), None, "off").to_json_string()).unwrap();
    let pc1 = j1.get("fastPaths").get("pacing");
    assert_eq!(pc1.get("intervalResets").as_f64(), 0.0);
    let dr1 = pc1.get("drain");
    assert_eq!((dr1.get("floorUs").as_f64(), dr1.get("plateauUs").as_f64()), (16_666.0, 0.0));
    assert_eq!((dr1.get("lastPreSkipLagUs").as_f64(), dr1.get("lastPostSkipLagUs").as_f64()), (25_000.0, 16_666.0));
    assert_eq!((dr1.get("probesImproved").as_f64(), dr1.get("probesUnchanged").as_f64(), dr1.get("floorLatches").as_f64()), (2.0, 0.0, 1.0));

    // Decreasing a monotonic drain counter triggers an interval reset.
    let mut p2 = p1;
    p2.drain_probes_improved = 0;
    let fp2 = FrameFastPaths::new(1, 2, rem, None).with_pacing(Some(p2));
    mon.observe(FrameObservation::FastPaths(&fp2));
    let j2 = JsonParser::parse(&mon.capture_export_at(t(base, 2_000), ExportMeta::default(), None, "off").to_json_string()).unwrap();
    assert_eq!(j2.get("fastPaths").get("pacing").get("intervalResets").as_f64(), 1.0);
}