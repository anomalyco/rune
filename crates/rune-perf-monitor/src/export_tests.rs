use std::cell::Cell;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameCacheCounts, FrameObservation, FrameOutcome, FrameStage, StageBoundary};

use super::*;

fn t(base: Instant, us: u64) -> Instant {
    base + Duration::from_micros(us)
}

fn cache_counts(mh: u32, mm: u32, ph: u32, pm: u32) -> FrameCacheCounts {
    let mut c = FrameCacheCounts::default();
    c.memo_hits = mh;
    c.memo_misses = mm;
    c.paint_hits = ph;
    c.paint_misses = pm;
    c
}

fn assert_send_sync_static<T: Send + Sync + 'static>() {}

// Minimal strict RFC 8259 JSON parser for validating CaptureExport output with zero external deps.
#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64, String),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    fn as_obj(&self) -> &BTreeMap<String, Json> {
        match self {
            Self::Obj(m) => m,
            other => panic!("expected JSON object, got {other:?}"),
        }
    }
    fn as_arr(&self) -> &[Json] {
        match self {
            Self::Arr(v) => v,
            other => panic!("expected JSON array, got {other:?}"),
        }
    }
    fn as_str(&self) -> &str {
        match self {
            Self::Str(s) => s,
            other => panic!("expected JSON string, got {other:?}"),
        }
    }
    fn as_f64(&self) -> f64 {
        match self {
            Self::Num(n, _) => *n,
            other => panic!("expected JSON number, got {other:?}"),
        }
    }
    fn get(&self, key: &str) -> &Json {
        self.as_obj().get(key).unwrap_or_else(|| panic!("missing JSON key {key:?}"))
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> Result<Json, String> {
        let mut p = Self { bytes: input.as_bytes(), pos: 0 };
        p.skip_ws();
        let v = p.value()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing bytes at {}", p.pos));
        }
        Ok(v)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> { self.bytes.get(self.pos).copied() }

    fn expect(&mut self, b: u8) -> Result<(), String> {
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected {:?} at {}", b as char, self.pos))
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek().ok_or_else(|| "unexpected EOF".to_string())? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(Json::Str),
            b't' => self.literal(b"true", Json::Bool(true)),
            b'f' => self.literal(b"false", Json::Bool(false)),
            b'n' => self.literal(b"null", Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            other => Err(format!("unexpected byte 0x{other:02x} at {}", self.pos)),
        }
    }

    fn literal(&mut self, lit: &[u8], val: Json) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.expect(b'{')?;
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(map));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            let val = self.value()?;
            if map.insert(key.clone(), val).is_some() {
                return Err(format!("duplicate JSON key {key:?}"));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(map));
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.expect(b'[')?;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                0x00..=0x1F => return Err(format!("unescaped control char 0x{b:02x} at {}", self.pos - 1)),
                b'\\' => {
                    let esc = self.bytes.get(self.pos).copied().ok_or("EOF in escape")?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(
                                self.bytes.get(self.pos..self.pos + 4).ok_or("short \\u escape")?,
                            )
                            .map_err(|e| e.to_string())?;
                            let code = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
                            self.pos += 4;
                            out.push(char::from_u32(code).ok_or("invalid scalar in \\u")?);
                        }
                        other => return Err(format!("invalid escape \\{}", other as char)),
                    }
                }
                _ => {
                    let start = self.pos - 1;
                    while self.pos < self.bytes.len()
                        && !matches!(self.bytes[self.pos], b'"' | b'\\' | 0x00..=0x1F)
                    {
                        self.pos += 1;
                    }
                    let chunk = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
                    out.push_str(chunk);
                }
            }
        }
        Err("unterminated string".to_string())
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') { self.pos += 1; }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) { self.pos += 1; }
            }
            _ => return Err(format!("invalid number at {start}")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("expected fraction digit at {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) { self.pos += 1; }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) { self.pos += 1; }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("expected exponent digit at {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) { self.pos += 1; }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        let val: f64 = raw.parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
        if !val.is_finite() {
            return Err(format!("non-finite number {raw:?}"));
        }
        Ok(Json::Num(val, raw.to_string()))
    }
}

#[test]
fn host_span_id_and_table_validation() {
    assert_send_sync_static::<CaptureExport>();
    assert!(HostSpanId::new(0).is_some());
    assert!(HostSpanId::new((MAX_HOST_SPANS - 1) as u8).is_some());
    assert!(HostSpanId::new(MAX_HOST_SPANS as u8).is_none());

    assert_eq!(HostSpanTable::new(&[]), Err(HostSpanError::EmptyTable));
    assert_eq!(HostSpanTable::new(&["ok", ""]), Err(HostSpanError::EmptyName { index: 1 }));
    assert_eq!(
        HostSpanTable::new(&["a", "b", "a"]),
        Err(HostSpanError::DuplicateName { first: 0, duplicate: 2 })
    );
    static TOO_MANY: [&str; 17] = [
        "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "s12", "s13",
        "s14", "s15", "s16",
    ];
    assert_eq!(
        HostSpanTable::new(&TOO_MANY),
        Err(HostSpanError::TooManySpans { count: 17, max: MAX_HOST_SPANS })
    );
    let table = HostSpanTable::new(&["servers.runtime", "run_per_server"]).unwrap();
    assert_eq!(table.names(), &["servers.runtime", "run_per_server"]);
}

#[test]
fn exclusive_parent_child_and_reentrant_host_span_subtraction() {
    let table = HostSpanTable::new(&["servers.runtime", "run_per_server", "plugins.poll"]).unwrap();
    let s_srv = HostSpanId::new(0).unwrap();
    let s_per = HostSpanId::new(1).unwrap();
    let s_plug = HostSpanId::new(2).unwrap();

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 100), FrameStage::Runtime, StageBoundary::Begin, Some(1));

    // Parent [150, 950] = 800 us total; child1 [250, 450] = 200 us; nested re-entrant s_srv [300, 380] = 80 us;
    // child2 [600, 750] = 150 us.
    // Expected exclusive:
    //   s_srv: (250-150) + (380-300) + (600-450) + (950-750) = 100 + 80 + 150 + 200 = 530 us
    //   s_per: (300-250) + (450-380) = 50 + 70 = 120 us
    //   s_plug: (750-600) = 150 us
    //   Total attributed in Runtime = 800 us; Runtime exclusive = 900 us -> uninstrumented = 100 us.
    let res = spans.record_host_span_at(s_srv, t(base, 150), t(base, 950), || {
        spans.record_host_span_at(s_per, t(base, 250), t(base, 450), || {
            spans.record_host_span_at(s_srv, t(base, 300), t(base, 380), || {})
        });
        spans.record_host_span_at(s_plug, t(base, 600), t(base, 750), || 42)
    });
    assert_eq!(res, 42);

    mon.observe_stage_parts(t(base, 1_000), FrameStage::Runtime, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 1_100), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 1_100), 1, FrameOutcome::Drawn, Some(0.9), Some(0.2), None, None);

    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("expected Available host attribution");
    };
    let entries = sum.entries();
    assert_eq!(entries.len(), 3);
    assert_eq!((entries[0].span_id, entries[0].us), (0, 530));
    assert_eq!((entries[1].span_id, entries[1].us), (2, 150));
    assert_eq!((entries[2].span_id, entries[2].us), (1, 120));
    assert_eq!(sum.runtime_attributed_us(), 800);
    assert_eq!(sum.omitted_us, 0);
}

#[test]
fn nested_rune_stage_suspends_and_resumes_runtime_host_span_with_reentrant_observe() {
    let table = HostSpanTable::new(&["runtime.dispatch", "view.timeline"]).unwrap();
    let s_rt = HostSpanId::new(0).unwrap();
    let s_view = HostSpanId::new(1).unwrap();

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(7));
    mon.observe_stage_parts(t(base, 0), FrameStage::Runtime, StageBoundary::Begin, Some(7));

    // Zero RefCell borrow held across closure: calling mon.observe_stage_parts inside works!
    spans.record_host_span_at(s_rt, t(base, 100), t(base, 900), || {
        mon.observe_stage_parts(t(base, 200), FrameStage::View, StageBoundary::Begin, Some(7));
        spans.record_host_span_at(s_view, t(base, 250), t(base, 400), || {});
        mon.observe_stage_parts(t(base, 500), FrameStage::View, StageBoundary::End, Some(7));

        mon.observe_stage_parts(t(base, 500), FrameStage::Layout, StageBoundary::Begin, Some(7));
        mon.observe_stage_parts(t(base, 550), FrameStage::Text, StageBoundary::Begin, Some(7));
        mon.observe_stage_parts(t(base, 650), FrameStage::Text, StageBoundary::End, Some(7));
        mon.observe_stage_parts(t(base, 700), FrameStage::Layout, StageBoundary::End, Some(7));
    });

    mon.observe_stage_parts(t(base, 1_000), FrameStage::Runtime, StageBoundary::End, Some(7));
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::End, Some(7));
    mon.observe_encoded_parts(t(base, 1_000), 7, FrameOutcome::Drawn, Some(1.0), Some(0.0), None, None);

    let snap = mon.snapshot(t(base, 1_000));
    let st = snap.frames().next().unwrap().stages.unwrap();
    assert_eq!(st.get(FrameStage::Runtime), Duration::from_micros(500));
    assert_eq!(st.get(FrameStage::View), Duration::from_micros(300));
    assert_eq!(st.get(FrameStage::Layout), Duration::from_micros(100));
    assert_eq!(st.get(FrameStage::Text), Duration::from_micros(100));

    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("expected Available");
    };
    // s_rt ran [100,200] + [700,900] = 300 us (suspended during View/Layout/Text).
    // s_view ran [250,400] = 150 us inside View.
    assert_eq!(sum.runtime_attributed_us(), 300);
    assert_eq!(sum.stage_attributed_us[4], 150); // View
    assert_eq!(sum.stage_attributed_us[6], 0); // Layout
    assert_eq!(sum.stage_attributed_us[7], 0); // Text
    assert_eq!(sum.entries().len(), 2);
    assert_eq!((sum.entries()[0].stage_idx, sum.entries()[0].span_id, sum.entries()[0].us), (3, 0, 300));
    assert_eq!((sum.entries()[1].stage_idx, sum.entries()[1].span_id, sum.entries()[1].us), (4, 1, 150));
    // attributed + uninstrumented == exclusive stage self-time
    let uninst_rt = 500 - sum.runtime_attributed_us();
    assert_eq!(uninst_rt, 200);
}

#[test]
fn poll_followups_accumulate_top_system_and_top_8_omitted_us() {
    static NAMES: [&str; 10] = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"];
    let table = HostSpanTable::new(&NAMES).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(0));
    mon.observe_stage_parts(t(base, 0), FrameStage::Runtime, StageBoundary::Begin, Some(0));

    // Two poll follow-ups accumulate into s0 and increment poll_count.
    let mut cur = 0u64;
    for pass in 0..2 {
        spans.note_poll_pass();
        let dur = if pass == 0 { 100 } else { 250 };
        spans.record_host_span_at(HostSpanId::new(0).unwrap(), t(base, cur), t(base, cur + dur), || {});
        cur += dur;
    }
    for i in 1..10u8 {
        let dur = u64::from(i) * 20;
        spans.record_host_span_at(HostSpanId::new(i).unwrap(), t(base, cur), t(base, cur + dur), || {});
        cur += dur;
    }
    // Strictly greater rule: tie keeps first system name.
    spans.record_system_sample("sys_fast", Duration::from_micros(50));
    spans.record_system_sample("sys_slow_a", Duration::from_micros(420));
    spans.record_system_sample("sys_slow_b", Duration::from_micros(420));
    spans.record_system_sample("sys_mid", Duration::from_micros(200));

    mon.observe_stage_parts(t(base, cur), FrameStage::Runtime, StageBoundary::End, Some(0));
    mon.observe_stage_parts(t(base, cur), FrameStage::Redraw, StageBoundary::End, Some(0));
    mon.observe_encoded_parts(t(base, cur), 0, FrameOutcome::Drawn, Some(1.0), Some(0.2), None, None);

    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("expected Available");
    };
    assert_eq!(sum.poll_count, 2);
    assert_eq!(sum.top_system, Some("sys_slow_a"));
    assert_eq!(sum.top_system_us, 420);
    assert_eq!(sum.entries().len(), EXPORT_TOP_SPANS);
    // s0 = 350, s9=180, s8=160, s7=140, s6=120, s5=100, s4=80, s3=60; omitted = s2(40) + s1(20) = 60.
    assert_eq!((sum.entries()[0].span_id, sum.entries()[0].us), (0, 350));
    assert_eq!((sum.entries()[7].span_id, sum.entries()[7].us), (3, 60));
    assert_eq!(sum.omitted_us, 60);
    assert_eq!(sum.runtime_attributed_us(), 350 + 900);
}

#[test]
fn invalid_host_spans_report_unavailable_while_preserving_valid_stages_and_work() {
    let table = HostSpanTable::new(&["a", "b"]).unwrap();
    let s_a = HostSpanId::new(0).unwrap();
    let s_b = HostSpanId::new(1).unwrap();
    let s_unknown = HostSpanId::new(5).unwrap();

    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    mon.set_visible(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    // 1. Unknown HostSpanId invalidates ONLY host attribution; stages and work stay valid.
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 100), FrameStage::Runtime, StageBoundary::Begin, Some(1));
    spans.record_host_span_at(s_unknown, t(base, 150), t(base, 250), || {});
    mon.observe_stage_parts(t(base, 400), FrameStage::Runtime, StageBoundary::End, Some(1));
    mon.observe_stage_parts(t(base, 500), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 500), 1, FrameOutcome::Drawn, Some(0.5), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::UnknownSpan)));
    let f1 = mon.snapshot(t(base, 500)).frames().last().unwrap();
    assert_eq!(f1.work, Some(Duration::from_micros(600)));
    assert_eq!(f1.stages.unwrap().get(FrameStage::Runtime), Duration::from_micros(300));

    // 2. Stack depth overflow (> MAX_SPAN_DEPTH) invalidates ONLY host attribution.
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    for d in 0..=MAX_SPAN_DEPTH {
        let _ = spans.enter_span_at(s_a, t(base, 1_000 + d as u64 * 10));
    }
    mon.observe_stage_parts(t(base, 1_500), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(t(base, 1_500), 2, FrameOutcome::Drawn, Some(0.4), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::SpanDepthOverflow)));
    assert!(mon.snapshot(t(base, 1_500)).frames().last().unwrap().stages.is_some());

    // 3. Unbalanced manual exit (out of order).
    mon.observe_stage_parts(t(base, 2_000), FrameStage::Redraw, StageBoundary::Begin, Some(3));
    let tok1 = spans.enter_span_at(s_a, t(base, 2_050)).unwrap();
    let _tok2 = spans.enter_span_at(s_b, t(base, 2_100)).unwrap();
    spans.exit_span_at(tok1, t(base, 2_150));
    mon.observe_stage_parts(t(base, 2_300), FrameStage::Redraw, StageBoundary::End, Some(3));
    mon.observe_encoded_parts(t(base, 2_300), 3, FrameOutcome::Drawn, Some(0.3), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::UnbalancedSpan)));
    assert!(mon.snapshot(t(base, 2_300)).frames().last().unwrap().stages.is_some());

    // 4. Unclosed span left open at owning stage end.
    mon.observe_stage_parts(t(base, 3_000), FrameStage::Redraw, StageBoundary::Begin, Some(4));
    let stale_tok = spans.enter_span_at(s_a, t(base, 3_050)).unwrap();
    mon.observe_stage_parts(t(base, 3_200), FrameStage::Redraw, StageBoundary::End, Some(4));
    mon.observe_encoded_parts(t(base, 3_200), 4, FrameOutcome::Drawn, Some(0.2), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::UnbalancedSpan)));

    // 5. Interrupted.
    mon.observe_stage_parts(t(base, 4_000), FrameStage::Redraw, StageBoundary::Begin, Some(5));
    mon.observe(FrameObservation::Interrupted);
    mon.observe_stage_parts(t(base, 4_200), FrameStage::Redraw, StageBoundary::End, Some(5));
    mon.observe_encoded_parts(t(base, 4_200), 5, FrameOutcome::Drawn, Some(0.2), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::Interrupted)));

    // 6. Sequence mismatch.
    mon.observe_stage_parts(t(base, 5_000), FrameStage::Redraw, StageBoundary::Begin, Some(6));
    mon.observe_stage_parts(t(base, 5_100), FrameStage::Redraw, StageBoundary::End, Some(6));
    mon.observe_encoded_parts(t(base, 5_100), 99, FrameOutcome::Drawn, Some(0.2), Some(0.1), None, None);
    assert_eq!(mon.last_host_attribution(), Some(HostAttribution::Unavailable(HostSpanInvalidReason::SequenceMismatch)));

    // 7. Repeated seq (e.g. web Unchanged closed without Encoded) resets cleanly, and stale token is ignored.
    mon.observe_stage_parts(t(base, 6_000), FrameStage::Redraw, StageBoundary::Begin, Some(10));
    spans.record_host_span_at(s_a, t(base, 6_050), t(base, 6_450), || {});
    mon.observe_stage_parts(t(base, 6_500), FrameStage::Redraw, StageBoundary::End, Some(10));
    // No Encoded emitted for first seq=10! Second seq=10 starts fresh:
    mon.observe_stage_parts(t(base, 7_000), FrameStage::Redraw, StageBoundary::Begin, Some(10));
    spans.exit_span_at(stale_tok, t(base, 7_050)); // stale generation -> ignored
    spans.record_host_span_at(s_b, t(base, 7_100), t(base, 7_250), || {});
    mon.observe_stage_parts(t(base, 7_300), FrameStage::Redraw, StageBoundary::End, Some(10));
    mon.observe_encoded_parts(t(base, 7_300), 10, FrameOutcome::Drawn, Some(0.3), Some(0.0), None, None);
    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("repeated seq should recover cleanly");
    };
    assert_eq!(sum.entries().len(), 1);
    assert_eq!((sum.entries()[0].span_id, sum.entries()[0].us), (1, 150));

    // 8. Panic unwind inside record_host_span_at pops guard cleanly so frame stays balanced.
    mon.observe_stage_parts(t(base, 8_000), FrameStage::Redraw, StageBoundary::Begin, Some(11));
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        spans.record_host_span_at(s_a, t(base, 8_100), t(base, 8_300), || {
            panic!("intentional unwind");
        });
    }));
    assert!(panicked.is_err());
    mon.observe_stage_parts(t(base, 8_400), FrameStage::Redraw, StageBoundary::End, Some(11));
    mon.observe_encoded_parts(t(base, 8_400), 11, FrameOutcome::Drawn, Some(0.4), Some(0.0), None, None);
    let HostAttribution::Available(sum) = mon.last_host_attribution().unwrap() else {
        panic!("panic unwind should still pop span cleanly");
    };
    assert_eq!(sum.entries()[0].us, 200);
}

#[test]
fn gate_disabled_performs_zero_clock_reads_and_runs_closure_once() {
    let table = HostSpanTable::new(&["work"]).unwrap();
    let id = HostSpanId::new(0).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap().with_host_span_table(table);
    let spans = mon.host_spans();
    let base = rune::time::now();
    let clock_calls = Cell::new(0usize);
    let ran = Cell::new(0usize);
    let clock = || {
        clock_calls.set(clock_calls.get() + 1);
        t(base, clock_calls.get() as u64 * 100)
    };

    // Gate OFF: zero clock reads, closure runs exactly once.
    let v = spans.record_host_span_with_clock(id, clock, || {
        ran.set(ran.get() + 1);
        123
    });
    assert_eq!(v, 123);
    assert_eq!(ran.get(), 1);
    assert_eq!(clock_calls.get(), 0);

    // Gate ON but outside Redraw: still zero clock reads!
    mon.set_visible(true);
    let _ = spans.record_host_span_with_clock(id, clock, || 456);
    assert_eq!(clock_calls.get(), 0);

    // Gate turned OFF mid-closure: entry read once, stale guard drop reads ZERO times!
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    spans.record_host_span_with_clock(id, clock, || {
        assert_eq!(clock_calls.get(), 1);
        mon.set_visible(false);
    });
    assert_eq!(clock_calls.get(), 1, "guard drop must not read clock when gate turned off");
}

#[test]
fn lazy_export_ring_allocation_freeze_preservation_and_release() {
    // export_capacity == 0 never allocates.
    let mut disabled = WindowMonitor::new(MonitorConfig { export_capacity: 0, ..Default::default() }).unwrap();
    disabled.set_export_recording(true);
    assert!(!disabled.is_export_ring_allocated());
    assert_eq!(disabled.export_frame_count(), 0);

    let mut mon = WindowMonitor::new(MonitorConfig { export_capacity: 4, ..Default::default() }).unwrap();
    mon.set_visible(true);
    assert!(!mon.is_export_ring_allocated());
    let base = rune::time::now();

    // Before recording is enabled, no frames are retained in export ring.
    mon.observe_encoded_parts(t(base, 0), 0, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    assert_eq!(mon.export_frame_count(), 0);

    // Enable recording -> lazily allocates; wrap-around retains latest 4.
    mon.set_export_recording(true);
    assert!(mon.is_export_ring_allocated());
    for i in 1..=6u64 {
        mon.observe_encoded_parts(t(base, i * 1_000), i, FrameOutcome::Drawn, Some(1.0), Some(0.5), None, None);
    }
    assert_eq!(mon.export_frame_count(), 4);

    // Disable while Live -> immediately drops heap buffer.
    mon.set_export_recording(false);
    assert!(!mon.is_export_ring_allocated());
    assert_eq!(mon.export_frame_count(), 0);

    // Re-enable, push frames, freeze, then disable recording -> preserved while Frozen!
    mon.set_export_recording(true);
    mon.observe_encoded_parts(t(base, 10_000), 10, FrameOutcome::Drawn, Some(6.0), Some(1.0), None, None);
    mon.control(Control::Freeze, t(base, 10_000));
    mon.set_export_recording(false);
    assert!(mon.is_export_ring_allocated());
    assert_eq!(mon.export_frame_count(), 1);
    // While frozen, new frames are ignored.
    mon.observe_encoded_parts(t(base, 11_000), 11, FrameOutcome::Drawn, Some(9.0), Some(1.0), None, None);
    assert_eq!(mon.export_frame_count(), 1);

    // Clear while frozen clears frames/counters without crashing.
    mon.control(Control::Clear, t(base, 12_000));
    assert_eq!(mon.export_frame_count(), 0);

    // Resuming drops the deferred ring since recording was turned off while frozen.
    mon.control(Control::Resume, t(base, 13_000));
    assert!(!mon.is_export_ring_allocated());

    // release_export_ring drops unconditionally even while frozen.
    mon.set_export_recording(true);
    mon.observe_encoded_parts(t(base, 14_000), 14, FrameOutcome::Drawn, Some(6.0), Some(1.0), None, None);
    mon.control(Control::Freeze, t(base, 14_000));
    mon.release_export_ring();
    assert!(!mon.is_export_ring_allocated());
    assert_eq!(mon.export_frame_count(), 0);
}

#[test]
fn non_drawn_stalls_retained_with_null_work_while_rolling_stats_stay_drawn_only() {
    let table = HostSpanTable::new(&["poll.work"]).unwrap();
    let s_poll = HostSpanId::new(0).unwrap();
    let mut mon = WindowMonitor::new(MonitorConfig {
        quiet_attempt_threshold_us: 500,
        ..Default::default()
    })
    .unwrap()
    .with_host_span_table(table);
    mon.set_visible(true);
    mon.set_export_recording(true);
    let spans = mon.host_spans();
    let base = rune::time::now();

    // 1. Quiet Unchanged (< 500 us) -> omitted & counted.
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(1));
    mon.observe_stage_parts(t(base, 200), FrameStage::Redraw, StageBoundary::End, Some(1));
    mon.observe_encoded_parts(t(base, 200), 1, FrameOutcome::Unchanged, Some(0.2), Some(0.0), None, None);

    // 2. Slow Unchanged (>= 500 us) -> retained with workUs = null.
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::Begin, Some(2));
    mon.observe_stage_parts(t(base, 1_100), FrameStage::Runtime, StageBoundary::Begin, Some(2));
    spans.record_host_span_at(s_poll, t(base, 1_100), t(base, 1_800), || {});
    mon.observe_stage_parts(t(base, 1_900), FrameStage::Runtime, StageBoundary::End, Some(2));
    mon.observe_stage_parts(t(base, 2_000), FrameStage::Redraw, StageBoundary::End, Some(2));
    mon.observe_encoded_parts(t(base, 2_000), 2, FrameOutcome::Unchanged, Some(1.0), Some(0.0), None, None);

    // 3. Quiet Skipped -> omitted.
    mon.observe_encoded_parts(t(base, 3_000), 3, FrameOutcome::Skipped, None, None, None, None);

    // Live rolling stats and plot ring stay strictly Drawn-only (0 drawn).
    let snap = mon.snapshot(t(base, 3_000));
    assert!(snap.latency().is_empty());
    assert_eq!(snap.frames().count(), 0);
    assert_eq!(mon.export_frame_count(), 1);

    let json = JsonParser::parse(&mon.capture_export_at(t(base, 3_000), ExportMeta::default(), None, "idle").to_json_string()).unwrap();
    let ring = json.get("summary").get("ring");
    assert_eq!(ring.get("retained").as_f64(), 1.0);
    assert_eq!(ring.get("omittedQuietAttempts").as_f64(), 2.0);
    assert_eq!(ring.get("outcomeCounts").get("drawn").as_f64(), 0.0);
    assert_eq!(ring.get("outcomeCounts").get("unchanged").as_f64(), 2.0);
    assert_eq!(ring.get("outcomeCounts").get("skipped").as_f64(), 1.0);

    let row = json.get("frames").get("rows").as_arr()[0].as_arr();
    assert_eq!(row[2].as_f64(), 1.0); // outcome = unchanged
    assert_eq!(row[3], Json::Null); // workUs = null for non-drawn attempt
    assert_eq!(row[11].as_arr().len(), 3); // [3, 0, 700]
}

#[test]
fn process_history_export_ring_deduplicates_preserves_footprint_and_frees_on_clear() {
    let mut hist = ProcessHistory::default();
    assert!(!hist.is_export_history_allocated());
    assert_eq!(hist.export_sample_count(), 0);

    let base = rune::time::now();
    let mk = |secs: u64, rss: Option<u64>, fp: Option<u64>| {
        let mut usage = Usage::default();
        usage.resident = rss;
        usage.footprint = fp;
        usage.private_commit = Some(500);
        MemorySample { at: base + Duration::from_secs(secs), usage, heap_live_bytes: None }
    };

    // Push 260 distinct seconds plus duplicate and out-of-order timestamps.
    for s in 0..260u64 {
        hist.push(mk(s, Some(1000 + s), if s == 259 { Some(2000) } else { None }));
    }
    assert!(hist.is_export_history_allocated());
    assert_eq!(hist.samples().count(), 24); // live sparkline untouched
    assert_eq!(hist.export_sample_count(), EXPORT_MEMORY_CAPACITY);

    // Duplicate timestamp replaces last in place without growing/evicting.
    hist.push(mk(259, Some(9999), Some(8888)));
    assert_eq!(hist.export_sample_count(), EXPORT_MEMORY_CAPACITY);
    let last = hist.export_samples().last().unwrap();
    assert_eq!(last.usage.resident, Some(9999));
    assert_eq!(last.usage.footprint, Some(8888));
    assert_eq!(last.heap_live_bytes, None);

    // Out-of-order timestamp ignored.
    hist.push(mk(100, Some(1), Some(1)));
    assert_eq!(hist.export_samples().last().unwrap().usage.resident, Some(9999));

    let first = hist.export_samples().next().unwrap();
    assert_eq!(first.usage.resident, Some(1020)); // oldest retained is s=20 (260 - 240)

    hist.release_export_history();
    assert!(!hist.is_export_history_allocated());
    assert_eq!(hist.samples().count(), 24); // sparkline preserved

    hist.push(mk(261, Some(1234), None));
    assert!(hist.is_export_history_allocated());
    hist.clear();
    assert!(!hist.is_export_history_allocated());
    assert_eq!(hist.export_sample_count(), 0);
    assert_eq!(hist.samples().count(), 0);
}

#[test]
fn json_export_valid_escaping_non_finite_iso8601_spikes_and_aggregations() {
    let table = HostSpanTable::new(&["span\"quote\\slash\n\t\x08\x0c\x01", "steady"]).unwrap();
    let s_esc = HostSpanId::new(0).unwrap();
    let s_steady = HostSpanId::new(1).unwrap();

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

    // Frame 10: calm draw
    mon.observe_stage_parts(t(base, 0), FrameStage::Redraw, StageBoundary::Begin, Some(10));
    mon.observe_stage_parts(t(base, 100), FrameStage::Runtime, StageBoundary::Begin, Some(10));
    spans.note_poll_pass();
    spans.record_host_span_at(s_steady, t(base, 100), t(base, 600), || {});
    spans.record_system_sample("sys_calm", Duration::from_micros(300));
    mon.observe_stage_parts(t(base, 900), FrameStage::Runtime, StageBoundary::End, Some(10));
    mon.observe_stage_parts(t(base, 1_000), FrameStage::Redraw, StageBoundary::End, Some(10));
    mon.record_cache(0, CacheCounts::new(40, 10));
    mon.observe_encoded_parts(
        t(base, 1_000),
        10,
        FrameOutcome::Drawn,
        Some(1.0),
        Some(0.5),
        Some(Duration::from_millis(4)),
        Some(cache_counts(90, 10, 80, 20)),
    );

    // Frame 11: breach spike (also becomes heldPeak -> must be deduplicated in spikes!)
    mon.observe_stage_parts(t(base, 20_000), FrameStage::Redraw, StageBoundary::Begin, Some(11));
    mon.observe_stage_parts(t(base, 20_000), FrameStage::Runtime, StageBoundary::Begin, Some(11));
    spans.note_poll_pass();
    spans.note_poll_pass();
    spans.record_host_span_at(s_esc, t(base, 20_500), t(base, 24_500), || {});
    spans.record_system_sample("sys\"spike", Duration::from_micros(3_800));
    mon.observe_stage_parts(t(base, 25_000), FrameStage::Runtime, StageBoundary::End, Some(11));
    mon.observe_stage_parts(t(base, 25_000), FrameStage::Present, StageBoundary::Begin, Some(11));
    mon.observe_stage_parts(t(base, 26_000), FrameStage::Present, StageBoundary::End, Some(11));
    mon.observe_stage_parts(t(base, 26_000), FrameStage::Redraw, StageBoundary::End, Some(11));
    mon.observe_encoded_parts(
        t(base, 26_000),
        11,
        FrameOutcome::Drawn,
        Some(5.0),
        Some(2.5),
        Some(Duration::from_millis(12)),
        Some(cache_counts(50, 50, 70, 30)),
    );

    // Frame 12: breach with no Redraw stages -> hostSpansMs and stagesMs must be null.
    mon.observe_encoded_parts(t(base, 40_000), 12, FrameOutcome::Drawn, Some(4.0), Some(2.0), None, None);

    let mut hist = ProcessHistory::default();
    let mut u0 = Usage::default();
    u0.resident = Some(100 << 20);
    u0.footprint = Some(80 << 20);
    hist.push(MemorySample { at: base, usage: u0, heap_live_bytes: Some(4096) });
    hist.record_rest_reclaim(base + Duration::from_secs(2), 100 << 20, 90 << 20);

    let meta = ExportMeta {
        app: "app\"test\\\r\n\x00",
        display_hz: Some(f32::NAN),
        scale_factor: f32::INFINITY,
        // 2026-12-05T12:34:56.789Z = 1_796_474_096_789 ms
        exported_at_ms: Some(1_796_474_096_789),
        viewport: [1920, 1080],
        window_count: 2,
        tab_count: 5,
        running_plugin_count: 1,
        server_count: 3,
        ..Default::default()
    };

    let raw = mon.capture_export_at(t(base, 40_000), meta, Some(&hist), "active").to_json_string();
    assert!(!raw.contains("NaN") && !raw.contains("inf") && !raw.contains("Inf"));

    let parsed = JsonParser::parse(&raw).expect("export must be strictly valid RFC 8259 JSON");
    assert_eq!(parsed.get("schema").as_str(), EXPORT_SCHEMA_VERSION);
    assert_eq!(parsed.get("exportedAt").as_str(), "2026-12-05T12:34:56.789Z");
    assert_eq!(parsed.get("meta").get("app").as_str(), "app\"test\\\r\n\x00");
    assert_eq!(parsed.get("meta").get("displayHz"), &Json::Null);
    assert_eq!(parsed.get("meta").get("scaleFactor"), &Json::Null);

    let top_spans = parsed.get("summary").get("topHostSpans").as_arr();
    assert_eq!(top_spans.len(), 2);
    assert_eq!(top_spans[0].get("totalMs").as_f64(), 4.0);
    assert_eq!(top_spans[0].get("breachTotalMs").as_f64(), 4.0);
    assert_eq!(top_spans[1].get("span").as_str(), "steady");
    assert_eq!(top_spans[1].get("breachTotalMs").as_f64(), 0.0);

    let top_sys = parsed.get("summary").get("topSystems").as_arr();
    assert_eq!(top_sys[0].get("name").as_str(), "sys\"spike");
    assert_eq!(top_sys[0].get("maxMs").as_f64(), 3.8);

    // Spikes deduplicated (seq 11 appears once even though in ExportRing, recent_breaches, and heldPeak)
    // and sorted descending by workMs: seq 11 (7.5 ms), seq 12 (6 ms).
    let spikes = parsed.get("spikes").as_arr();
    assert_eq!(spikes.len(), 2);
    assert_eq!(spikes[0].get("seq").as_f64(), 11.0);
    assert_eq!(spikes[0].get("workMs").as_f64(), 7.5);
    assert_eq!(spikes[0].get("uninstrumentedRuntimeMs").as_f64(), 1.0); // 5 ms runtime - 4 ms span
    assert_eq!(spikes[1].get("seq").as_f64(), 12.0);
    assert_eq!(spikes[1].get("stagesMs"), &Json::Null);
    assert_eq!(spikes[1].get("hostSpansMs"), &Json::Null);
    assert_eq!(spikes[1].get("uninstrumentedRuntimeMs"), &Json::Null);

    assert_eq!(parsed.get("memory").get("primary").as_str(), "footprint");
    assert_eq!(parsed.get("summary").get("ring").get("hostUnavailableCount").as_f64(), 1.0);
    assert_eq!(parsed.get("frames").get("seqBase").as_f64(), 10.0);
    assert_eq!(parsed.get("frames").get("rows").as_arr().len(), 3);

    // Verify calendar edge dates (epoch, 2000 leap day, 2024 leap day, 2100 non-leap, None).
    for (ms, expected) in [
        (0u64, "1970-01-01T00:00:00.000Z"),
        (951_782_400_000, "2000-02-29T00:00:00.000Z"),
        (1_709_251_199_999, "2024-02-29T23:59:59.999Z"),
        (4_107_542_400_000, "2100-03-01T00:00:00.000Z"),
    ] {
        let m = ExportMeta { exported_at_ms: Some(ms), ..Default::default() };
        let j = JsonParser::parse(&mon.capture_export_at(t(base, 40_000), m, None, "off").to_json_string()).unwrap();
        assert_eq!(j.get("exportedAt").as_str(), expected);
    }
    let m_none = ExportMeta { exported_at_ms: None, ..Default::default() };
    let j_none = JsonParser::parse(&mon.capture_export_at(t(base, 40_000), m_none, None, "off").to_json_string()).unwrap();
    assert_eq!(j_none.get("exportedAt"), &Json::Null);
}