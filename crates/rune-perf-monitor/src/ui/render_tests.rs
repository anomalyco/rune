use std::collections::BTreeMap;
use std::time::Duration;

use rune::time::Instant;
use rune::{Cx, El, Env, FrameOutcome, FrameStage, Runtime, StageBoundary, col};

use super::*;
use crate::{CacheCounts, Control, MemorySample, Usage};

fn at_ms(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn mem_sample(at: Instant, resident_mb: u64, heap_mb: i64) -> MemorySample {
    let mut usage = Usage::default();
    usage.resident = Some(resident_mb * 1024 * 1024);
    usage.resident_peak = Some((resident_mb + 12) * 1024 * 1024);
    usage.anonymous_resident = Some(resident_mb.saturating_sub(16) * 1024 * 1024);
    usage.private_commit = Some((resident_mb + 20) * 1024 * 1024);
    MemorySample {
        at,
        usage,
        heap_live_bytes: Some(heap_mb * 1024 * 1024),
    }
}

fn push_drawn_with_stage(
    panel: &PerfPanelState,
    at: Instant,
    seq: u64,
    stage: FrameStage,
    work_ms: f64,
) {
    let obs = panel.observer();
    let dur = Duration::from_secs_f64(work_ms / 1_000.0);
    obs.observe_stage_parts_for_test(at, stage, StageBoundary::Begin, Some(seq));
    obs.observe_stage_parts_for_test(at + dur, stage, StageBoundary::End, Some(seq));
    obs.observe_encoded_parts_for_test(
        at + dur,
        seq,
        FrameOutcome::Drawn,
        Some(work_ms * 0.7),
        Some(work_ms * 0.3),
        Some(Duration::from_millis(2)),
        None,
    );
}

// ---- Minimal RFC 8259 JSON parser (zero external crate deps) ------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> Result<JsonVal, String> {
        let mut p = Self {
            bytes: input.as_bytes(),
            pos: 0,
        };
        let val = p.value()?;
        p.ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing bytes at {}", p.pos));
        }
        Ok(val)
    }

    fn ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, ch: u8) -> Result<(), String> {
        self.ws();
        match self.peek() {
            Some(b) if b == ch => {
                self.pos += 1;
                Ok(())
            }
            other => Err(format!(
                "expected {:?}, got {other:?} at {}",
                ch as char, self.pos
            )),
        }
    }

    fn value(&mut self) -> Result<JsonVal, String> {
        self.ws();
        match self.peek() {
            Some(b'n') => self.lit(b"null", JsonVal::Null),
            Some(b't') => self.lit(b"true", JsonVal::Bool(true)),
            Some(b'f') => self.lit(b"false", JsonVal::Bool(false)),
            Some(b'"') => self.string().map(JsonVal::Str),
            Some(b'[') => self.array(),
            Some(b'{') => self.object(),
            Some(b'-' | b'0'..=b'9') => self.number(),
            other => Err(format!("unexpected byte {other:?} at {}", self.pos)),
        }
    }

    fn lit(&mut self, expected: &[u8], out: JsonVal) -> Result<JsonVal, String> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(out)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos).ok_or("eof in escape")?;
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
                            let hex = self.bytes.get(self.pos..self.pos + 4).ok_or("short \\u")?;
                            self.pos += 4;
                            let s = std::str::from_utf8(hex).map_err(|e| e.to_string())?;
                            let code = u16::from_str_radix(s, 16).map_err(|e| e.to_string())?;
                            let ch = char::from_u32(u32::from(code)).ok_or("bad scalar")?;
                            out.push(ch);
                        }
                        other => return Err(format!("bad escape {other}")),
                    }
                }
                0x00..=0x1F => return Err(format!("unescaped control byte {b:#x}")),
                _ => {
                    let start = self.pos - 1;
                    while self.pos < self.bytes.len()
                        && !matches!(self.bytes[self.pos], b'"' | b'\\' | 0x00..=0x1F)
                    {
                        self.pos += 1;
                    }
                    let chunk = std::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|e| e.to_string())?;
                    out.push_str(chunk);
                }
            }
        }
        Err("unterminated string".to_owned())
    }

    fn number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        let n: f64 = s
            .parse()
            .map_err(|e: std::num::ParseFloatError| e.to_string())?;
        Ok(JsonVal::Num(n))
    }

    fn array(&mut self) -> Result<JsonVal, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                other => return Err(format!("expected , or ] got {other:?}")),
            }
        }
    }

    fn object(&mut self) -> Result<JsonVal, String> {
        self.expect(b'{')?;
        let mut map = BTreeMap::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            let key = self.string()?;
            self.expect(b':')?;
            let val = self.value()?;
            map.insert(key, val);
            self.ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(map));
                }
                other => return Err(format!("expected , or }} got {other:?}")),
            }
        }
    }
}

// ---- Export formatting --------------------------------------------------------------------------

#[test]
fn export_formats_valid_json_and_generic_default_title() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 140, 70)));
    let mut panel = PerfPanelState::default();
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 20), 1, FrameStage::Layout, 3.2);
    panel.record_cache(0, CacheCounts::new(90, 10));
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 300), 0.3, true);
    let snap = panel.snapshot().unwrap();

    let spans = [PerfSpanEntry::new("render\"pass\\1\nline", 450)
        .with_stage("view")
        .with_share_pct(35.0)];
    let gauges =
        [PerfByteGauge::new("cache\tprimary", 4 * 1024 * 1024).with_detail("quoted \"detail\"")];
    let attr = PerfAttribution {
        spans: &spans,
        gauges: &gauges,
    };

    let default_txt = format_summary_text(None, &snap, attr);
    assert!(default_txt.starts_with("Rune Performance Snapshot\n"));
    assert!(!default_txt.to_ascii_lowercase().contains("opencode"));
    assert!(default_txt.contains("spans:"));
    assert!(default_txt.contains("gauges:"));

    let custom_title = "Custom \"Studio\" \\ Panel";
    let json = format_summary_json(Some(custom_title), &snap, attr);
    let parsed = JsonParser::parse(&json).expect("summary JSON must be valid RFC 8259");
    let JsonVal::Obj(root) = parsed else {
        panic!("expected JSON object")
    };
    assert_eq!(
        root.get("schema"),
        Some(&JsonVal::Str(SUMMARY_SCHEMA_VERSION.to_owned()))
    );
    assert_eq!(
        root.get("title"),
        Some(&JsonVal::Str(custom_title.to_owned()))
    );
    let JsonVal::Arr(js_spans) = root.get("spans").unwrap() else {
        panic!("expected spans array")
    };
    assert_eq!(js_spans.len(), 1);
    let JsonVal::Arr(js_gauges) = root.get("gauges").unwrap() else {
        panic!("expected gauges array")
    };
    assert_eq!(js_gauges.len(), 1);
}

// ---- GPU shapes & headless UI rendering ---------------------------------------------------------

#[test]
fn charts_build_for_all_kinds_themes_and_edge_sizes() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 120, 60)));
    assert!(feed.push_sample(mem_sample(at_ms(base, 1_000), 124, 62)));
    assert!(feed.push_sample(mem_sample(at_ms(base, 2_000), 122, 61)));
    feed.record_rest_reclaim(at_ms(base, 1_500), 124 * 1024 * 1024, 120 * 1024 * 1024);

    let mut panel = PerfPanelState::default();
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 10), 1, FrameStage::Layout, 2.5);
    push_drawn_with_stage(&panel, at_ms(base, 20), 2, FrameStage::Paint, 9.2);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);
    let snap = panel.snapshot().unwrap();

    let kinds = [
        PerfChartKind::Histogram,
        PerfChartKind::Alloc,
        PerfChartKind::TapeH,
        PerfChartKind::TapeV,
        PerfChartKind::StageRing,
        PerfChartKind::MemorySpark,
        PerfChartKind::MemorySparkMini,
    ];
    for theme in [PerfTheme::dark(), PerfTheme::light()] {
        for kind in kinds {
            assert!(
                build_shape(kind, &snap, &theme, [0.0, 0.0], 1.0, &ChartOpts::default()).is_empty()
            );
            assert!(
                build_shape(
                    kind,
                    &snap,
                    &theme,
                    [f32::NAN, 40.0],
                    2.0,
                    &ChartOpts::default()
                )
                .is_empty()
            );
            let sh = build_shape(
                kind,
                &snap,
                &theme,
                [240.0, 80.0],
                2.0,
                &ChartOpts::default(),
            );
            if kind != PerfChartKind::Alloc {
                assert!(!sh.is_empty(), "{kind:?} should emit geometry");
            }
        }
    }
}

struct Harness {
    panel: PerfPanelState,
    actions: Vec<PerfAction>,
}

fn harness_view(s: &Harness, cx: &mut Cx<Harness>) -> El {
    let spans = [PerfSpanEntry::new("host.tick", 320).with_stage("runtime")];
    let gauges = [PerfByteGauge::new("host.cache", 2 * 1024 * 1024)];
    col().w_full().h_full().child(
        PerfPanel::new(&s.panel)
            .attribution(PerfAttribution {
                spans: &spans,
                gauges: &gauges,
            })
            .view(cx, |h: &mut Harness, act, _tx| h.actions.push(act)),
    )
}

#[test]
fn headless_runtime_renders_all_four_layouts_and_dispatches_actions() {
    let base = rune::time::now();
    let mut feed = PerfProcessFeed::manual();
    assert!(feed.push_sample(mem_sample(base, 130, 65)));
    assert!(feed.push_sample(mem_sample(at_ms(base, 1_000), 132, 66)));

    let panel = PerfPanelState::default();
    let mut rt = Runtime::new(
        Harness {
            panel,
            actions: Vec::new(),
        },
        harness_view,
        (1_100.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(
        rt.presented("perf-panel-hidden").map(|(r, _)| (r[2], r[3])),
        Some((0.0, 0.0))
    );
    assert!(rt.find("perf-bottom-card").is_none());
    assert!(rt.find("perf-right-card").is_none());

    let _out = rt.state.panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&rt.state.panel, at_ms(base, 20), 1, FrameStage::Paint, 3.0);
    let _out = rt
        .state
        .panel
        .poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);

    for layout in [
        PerfLayout::BottomTape,
        PerfLayout::BottomFull,
        PerfLayout::RightTape,
        PerfLayout::RightFull,
    ] {
        rt.state.panel.set_layout(layout);
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        let tree = rt.accessibility_tree();
        let has_region = tree
            .nodes
            .iter()
            .any(|(_, n)| n.label() == Some(DEFAULT_PANEL_TITLE));
        assert!(has_region, "missing accessible region label in {layout:?}");
    }

    // Verify BottomFull interactive controls emit expected PerfAction intents on press.
    rt.state.panel.set_layout(PerfLayout::BottomFull);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    for (key, expected) in [
        ("ctl-pause", PerfAction::Control(Control::Freeze)),
        ("ctl-copy", PerfAction::CopySummary),
        ("ctl-export", PerfAction::ExportTrace),
        ("bf-flip", PerfAction::SetLayout(PerfLayout::RightFull)),
        ("perf-bottom-close", PerfAction::Close),
    ] {
        rt.state.actions.clear();
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("missing control key {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.actions,
            vec![expected],
            "control {key} emitted wrong action"
        );
    }

    // Cleanly close and verify zero lingering leases.
    rt.state.panel.close();
    assert_eq!(feed.active_leases(), 0);
}
