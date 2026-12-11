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

struct ParityHarness {
    panel: PerfPanelState,
    rtl: bool,
    auto_compact: bool,
    viewport_override: Option<[f32; 2]>,
    close_hint: Option<String>,
}

fn parity_view(s: &ParityHarness, cx: &mut Cx<ParityHarness>) -> El {
    let spans = [PerfSpanEntry::new("host.tick", 320).with_stage("runtime")];
    let gauges = [
        PerfByteGauge::new("host.cache_a", 6 * 1024 * 1024),
        PerfByteGauge::new("host.cache_b", 3 * 1024 * 1024),
        PerfByteGauge::new("host.cache_c", 1024 * 1024),
    ];
    let mut builder = PerfPanel::new(&s.panel)
        .auto_compact(s.auto_compact)
        .attribution(PerfAttribution {
            spans: &spans,
            gauges: &gauges,
        });
    if let Some([w, h]) = s.viewport_override {
        builder = builder.viewport(w, h);
    }
    if let Some(hint) = &s.close_hint {
        builder = builder.close_shortcut_hint(hint.clone());
    }
    let root = col()
        .w_full()
        .h_full()
        .child(builder.view(cx, |_: &mut ParityHarness, _, _| {}));
    if s.rtl {
        root.dir(rune::Direction::Rtl)
    } else {
        root
    }
}

fn elem_by_key<'a>(elems: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elems
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

#[test]
fn headless_runtime_auto_collapses_small_viewports_and_caps_bottom_full_height() {
    let base = launch_origin();
    let mut feed = PerfProcessFeed::manual().with_origin(base);
    assert!(feed.push_sample(mem_sample(base, 130, 65)));
    assert!(feed.push_sample(mem_sample(at_ms(base, 1_000), 132, 66)));

    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 20), 1, FrameStage::Paint, 3.0);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);

    // Height < 340 pt auto-collapses BottomFull -> BottomTape without mutating saved layout.
    let mut rt = Runtime::new(
        ParityHarness {
            panel,
            rtl: false,
            auto_compact: true,
            viewport_override: Some([1_000.0, 320.0]),
            close_hint: None,
        },
        parity_view,
        (1_000.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.panel.layout(), PerfLayout::BottomFull);
    assert!(rt.find("perf-bottom-tape").is_some());
    assert!(rt.find("perf-bottom-full").is_none());
    assert!(rt.find("perf-bottom-toggle").is_none());
    let elems = rt.elements();
    assert!((elem_by_key(&elems, "perf-bottom-card").target[3] - BOTTOM_TAPE_HEIGHT).abs() < 0.5);

    // 420x360 Settings popout: BottomFull stays expanded and caps to floor(360 * 0.48) = 172 pt.
    rt.state.viewport_override = Some([420.0, 360.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.find("perf-bottom-full").is_some());
    assert!(rt.find("perf-bottom-toggle").is_some());
    let elems = rt.elements();
    let card = elem_by_key(&elems, "perf-bottom-card");
    assert!(
        (card.target[3] - 172.0).abs() < 0.5,
        "expected target height 172.0, got {} (rect {})",
        card.target[3],
        card.rect[3]
    );
    assert!((card.radius - CARD_CORNER_RADIUS).abs() < 1e-3);

    // With auto_compact disabled at height = 300 pt, BottomFull hits the 156 pt floor.
    rt.state.auto_compact = false;
    rt.state.viewport_override = Some([1_000.0, 300.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let elems = rt.elements();
    assert!((elem_by_key(&elems, "perf-bottom-card").target[3] - BOTTOM_FULL_MIN_HEIGHT).abs() < 0.5);

    // Unspecified height (0.0) keeps the default 224 pt height.
    rt.state.auto_compact = true;
    rt.state.viewport_override = Some([1_000.0, 0.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let elems = rt.elements();
    assert!((elem_by_key(&elems, "perf-bottom-card").target[3] - BOTTOM_FULL_HEIGHT).abs() < 0.5);

    // Narrow right edge (420x360 -> right_full_width = 132 < 220 pt) auto-collapses RightFull -> RightTape.
    rt.state.panel.set_layout(PerfLayout::RightFull);
    rt.state.viewport_override = Some([420.0, 360.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.panel.layout(), PerfLayout::RightFull);
    assert!(rt.find("perf-right-tape").is_some());
    assert!(rt.find("perf-right-full").is_none());
    assert!(rt.find("perf-right-toggle").is_none());
    let elems = rt.elements();
    assert!((elem_by_key(&elems, "perf-right-card").target[2] - RIGHT_TAPE_WIDTH).abs() < 0.5);

    // Expanding viewport restores RightFull automatically (saved layout stayed RightFull).
    rt.state.viewport_override = Some([1_100.0, 680.0]);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.find("perf-right-full").is_some());
    assert!(rt.find("perf-right-toggle").is_some());
    let elems = rt.elements();
    let rcard = elem_by_key(&elems, "perf-right-card");
    assert!((rcard.target[2] - RIGHT_FULL_MIN_WIDTH).abs() < 0.5);
    assert!((rcard.radius - CARD_CORNER_RADIUS).abs() < 1e-3);

    rt.state.panel.close();
}

#[test]
fn headless_runtime_polish_radius_rtl_chevron_close_hint_tooltips_and_heap_row() {
    use std::f32::consts::FRAC_PI_2;

    let base = launch_origin();
    let mut feed = PerfProcessFeed::manual().with_origin(base);
    for i in 0..6u64 {
        assert!(feed.push_sample(mem_sample(
            at_ms(base, i * 10_000),
            130 + i * 4,
            60 + (i as i64) * 2,
        )));
    }
    feed.record_rest_reclaim(at_ms(base, 35_000), 146 * 1024 * 1024, 142 * 1024 * 1024);

    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomTape);
    let _out = panel.show(&mut feed, base, 0.0);
    push_drawn_with_stage(&panel, at_ms(base, 20), 1, FrameStage::Paint, 3.0);
    let _out = panel.poll_with_clock(&mut feed, at_ms(base, 2_100), 2.1, true);

    let mut rt = Runtime::new(
        ParityHarness {
            panel,
            rtl: false,
            auto_compact: true,
            viewport_override: None,
            close_hint: Some("Ctrl+Shift+F3".to_owned()),
        },
        parity_view,
        (1_100.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // BottomTape: 10 pt corner radius, close shortcut tooltip, rich memory tooltip.
    let elems = rt.elements();
    assert!((elem_by_key(&elems, "perf-bottom-card").radius - 10.0).abs() < 1e-3);
    assert_eq!(
        elem_by_key(&elems, "perf-bottom-close").help.as_deref(),
        Some("Hide performance monitor (Ctrl+Shift+F3)")
    );
    let bt_tip = elem_by_key(&elems, "bt-mem")
        .help
        .as_deref()
        .expect("bt-mem tooltip");
    for needle in ["Heap live", "RSS", "Commit", "-4 MB", "MB/s"] {
        assert!(bt_tip.contains(needle), "missing {needle:?} in {bt_tip:?}");
    }
    assert!(bt_tip.to_ascii_lowercase().contains("peak"));

    // Whitespace-only shortcut hint is ignored.
    rt.state.close_hint = Some("   ".to_owned());
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let elems = rt.elements();
    assert_eq!(
        elem_by_key(&elems, "perf-bottom-close").help.as_deref(),
        Some("Hide performance monitor")
    );

    // BottomFull & RightFull keep "Heap live" rendered alongside 3 custom PerfByteGauge rows,
    // reclaim the 18 pt allocation-footer reserve into the histogram tray, and restore the
    // leading "Cache" label + right-aligned text_chrome hit rates in Stages.
    for layout in [PerfLayout::BottomFull, PerfLayout::RightFull] {
        rt.state.panel.set_layout(layout);
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        let elems = rt.elements();
        let texts: Vec<String> = elems.iter().filter_map(|e| e.text.clone()).collect();
        assert!(
            texts.iter().any(|t| t == "Heap live"),
            "missing Heap live row in {layout:?}: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "host.cache_a"),
            "missing custom gauge row in {layout:?}"
        );
        if layout == PerfLayout::BottomFull {
            // inner_h = 204, unstacked plot_h = 204 - 75 = 129, tray_h = 135 (exact fit).
            let tray = elem_by_key(&elems, "bf-hist-tray");
            assert!(
                (tray.target[3] - 135.0).abs() < 0.5,
                "expected reclaimed bf-hist-tray height 135, got {}",
                tray.target[3]
            );
        } else {
            // RightFull shows inline cache footer with leading "Cache" and right-aligned values.
            assert!(texts.iter().any(|t| t == "Cache"), "missing Cache footer label");
            let cache_row = elem_by_key(&elems, "rf-caches");
            let app_item = elem_by_key(&elems, "rf-ca");
            let row_right = cache_row.target[0] + cache_row.target[2];
            let app_right = app_item.target[0] + app_item.target[2];
            assert!(
                (row_right - app_right).abs() < 1.5,
                "expected right-aligned cache footer (row_right={row_right}, app_right={app_right})"
            );
            let rf_cm_idx = elems
                .iter()
                .position(|e| e.key.as_deref() == Some("rf-cm"))
                .expect("rf-cm");
            let val_el = elems
                .iter()
                .filter(|e| e.parent == Some(rf_cm_idx))
                .nth(1)
                .expect("rf-cm value text");
            assert_eq!(val_el.text_color, Some(PerfTheme::dark().text_chrome));
            assert!((val_el.text_style.as_ref().unwrap().size - 11.0).abs() < 1e-3);
            assert!((val_el.text_style.as_ref().unwrap().weight - 500.0).abs() < 1e-3);
            // inner_h = 652, frame_h = floor(652 * 0.37) = 241, plot_h = 241 - 99 = 142, tray_h = 148.
            let tray = elem_by_key(&elems, "rf-hist-tray");
            assert!(
                (tray.target[3] - 148.0).abs() < 0.5,
                "expected reclaimed rf-hist-tray height 148, got {}",
                tray.target[3]
            );
        }
        #[cfg(target_os = "windows")]
        for win_label in ["RSS", "Shared WS", "Commit", "Heap live"] {
            assert!(
                texts.iter().any(|t| t == win_label),
                "missing Windows row {win_label:?} in {layout:?}: {texts:?}"
            );
        }
    }

    // RightTape: 10 pt radius, rich rt-mem tooltip, and RTL chevron mirroring.
    rt.state.panel.set_layout(PerfLayout::RightTape);
    rt.state.rtl = false;
    rt.invalidate();
    rt.frame(0.0);
    // Recreate clean LTR and RTL runtimes so initial pose rotation is read without spring lag.
    for (rtl, layout, expected_rot) in [
        (false, PerfLayout::RightTape, -FRAC_PI_2),
        (false, PerfLayout::RightFull, FRAC_PI_2),
        (true, PerfLayout::RightTape, FRAC_PI_2),
        (true, PerfLayout::RightFull, -FRAC_PI_2),
    ] {
        let mut p = PerfPanelState::default()
            .with_origin(base)
            .with_layout(layout);
        let _out = p.show(&mut feed, base, 0.0);
        let _out = p.poll_with_clock(&mut feed, at_ms(base, 2_200), 2.2, true);
        let mut dir_rt = Runtime::new(
            ParityHarness {
                panel: p,
                rtl,
                auto_compact: true,
                viewport_override: None,
                close_hint: None,
            },
            parity_view,
            (1_100.0, 680.0),
            Env::new(true, 1.0),
        );
        dir_rt.frame(0.0);
        let rot = dir_rt
            .presented_pose("perf-right-toggle-glyph")
            .expect("right toggle glyph pose")
            .rotation();
        assert!(
            (rot - expected_rot).abs() < 1e-3,
            "rtl={rtl} layout={layout:?}: expected rot {expected_rot}, got {rot}"
        );
        if layout == PerfLayout::RightTape && !rtl {
            let elems = dir_rt.elements();
            assert!((elem_by_key(&elems, "perf-right-card").radius - 10.0).abs() < 1e-3);
            let rt_tip = elem_by_key(&elems, "rt-mem")
                .help
                .as_deref()
                .expect("rt-mem tooltip");
            for needle in ["Heap live", "RSS", "Commit", "-4 MB", "MB/s"] {
                assert!(rt_tip.contains(needle), "missing {needle:?} in {rt_tip:?}");
            }
        }
        dir_rt.state.panel.close();
    }

    rt.state.panel.close();
}

#[test]
fn live_chart_pace_throttles_165hz_bumps_to_30hz_and_flushes_immediately() {
    let base = launch_origin();
    let mut feed = PerfProcessFeed::manual().with_origin(base);
    let mut panel = PerfPanelState::default()
        .with_origin(base)
        .with_layout(PerfLayout::BottomFull);
    let _out = panel.show(&mut feed, base, 0.0);
    let obs = panel.observer();
    let gen_cell = obs.drawn_gen();
    let start_gen = gen_cell.get();

    // 18 frames at 4 ms intervals (~250 Hz over 68 ms): paced at 7 ms (bumps every 8 ms -> 9 total),
    // while 60 Hz (16.7 ms) and 120 Hz ProMotion (8.33 ms) advance 1:1 without beat judder.
    for i in 0..18u64 {
        obs.observe_encoded_parts_for_test(at_ms(base, i * 4), i + 1, FrameOutcome::Drawn, Some(2.0), Some(0.5), None, None);
    }
    assert_eq!(panel.live_ring_bars().len(), 18);
    assert_eq!(gen_cell.get() - start_gen, 9, "250 Hz burst must coalesce to 7 ms pacing");

    // Ceiling step-up bumps drawn_gen immediately even inside the 7 ms pacing window (2 ms after t=64 ms).
    let before_spike = gen_cell.get();
    obs.observe_encoded_parts_for_test(at_ms(base, 66), 19, FrameOutcome::Drawn, Some(24.0), Some(2.0), None, None);
    assert!(panel.ceil_ms() > 8.0);
    assert_eq!(gen_cell.get(), before_spike + 1, "ceiling step-up must bypass pacing");

    // Trailing frame inside the 7 ms window buffers in Pending, then flushes on Publish.
    obs.observe_encoded_parts_for_test(at_ms(base, 68), 20, FrameOutcome::Drawn, Some(2.0), Some(0.5), None, None);
    assert_eq!(gen_cell.get(), before_spike + 1);
    let pub_out = panel.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);
    assert!(pub_out.changed);
    assert_eq!(gen_cell.get(), before_spike + 2, "snapshot publish must flush buffered trailing bars");

    // Control::Clear resets pacing and bumps drawn_gen immediately.
    panel.control(Control::Clear, at_ms(base, 410), &feed);
    assert_eq!(gen_cell.get(), before_spike + 3);
    panel.close();
}

#[test]
fn steady_1hz_ticks_keep_memos_valid_and_chart_trays_layer_free() {
    let base = launch_origin();

    for scale in [1.0f32, 1.5f32] {
        let mut feed = PerfProcessFeed::manual().with_origin(base);
        assert!(feed.push_sample(mem_sample(base, 140, 64)));
        assert!(feed.push_sample(mem_sample(at_ms(base, 1_000), 140, 64)));

        let mut p = PerfPanelState::default()
            .with_origin(base)
            .with_layout(PerfLayout::BottomFull);
        let _out = p.show(&mut feed, base, 0.0);
        push_drawn_with_stage(&p, at_ms(base, 20), 1, FrameStage::Paint, 3.0);
        let _out = p.poll_with_clock(&mut feed, at_ms(base, 400), 0.4, true);

        let mut rt = Runtime::new(
            ParityHarness {
                panel: p,
                rtl: false,
                auto_compact: true,
                viewport_override: None,
                close_hint: None,
            },
            parity_view,
            (1_100.0, 680.0),
            Env::new(true, scale),
        );
        rt.verify_memos(rune::memo::MemoVerifyMode::STRICT);
        rt.frame(0.0);

        let mut tray_rt = Runtime::new(
            (),
            |_, _| {
                let theme = PerfTheme::dark();
                col()
                    .w(240.0)
                    .h(140.0)
                    .px(12.0)
                    .py(12.0)
                    .radius(CARD_CORNER_RADIUS)
                    .clip_rounded(CARD_CORNER_RADIUS)
                    .child(
                        chart_tray(
                            "t-hist",
                            &theme,
                            6.0,
                            3.0,
                            rune::el().w_full().h_full().fill(theme.bar_calm),
                        )
                        .w_full()
                        .h(96.0),
                    )
            },
            (240.0, 140.0),
            Env::new(true, scale),
        );
        tray_rt.frame(0.0);
        let layer_count = tray_rt
            .instances()
            .iter()
            .filter(|i| i.params[1] == rune::render::KIND_LAYER)
            .count();
        assert_eq!(
            layer_count, 0,
            "chart_tray must not create isolated GPU layers at scale {scale}"
        );

        // Steady 1 Hz tick with identical formatted values: memos reuse with zero stale diffs.
        push_drawn_with_stage(&rt.state.panel, at_ms(base, 1_400), 2, FrameStage::Paint, 3.0);
        let _out = rt
            .state
            .panel
            .poll_with_clock(&mut feed, at_ms(base, 1_500), 1.5, true);
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        assert!(rt.stale_memo_reuses().is_empty());

        // Subsequent tick with updated memory and stage values reflects the new text cleanly.
        assert!(feed.push_sample(mem_sample(at_ms(base, 2_500), 176, 80)));
        push_drawn_with_stage(&rt.state.panel, at_ms(base, 2_600), 3, FrameStage::Layout, 4.2);
        let _out = rt
            .state
            .panel
            .poll_with_clock(&mut feed, at_ms(base, 2_700), 2.7, true);
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        assert!(rt.stale_memo_reuses().is_empty());
        rt.state.panel.close();
    }
}

#[test]
fn memo_format_keys_match_binary64_tie_rounding_and_seeded_sparklines() {
    use super::format::{
        format_1_key, format_2_key, format_alloc_mean_key, format_bytes_mb_key,
        format_cache_pct_key,
    };

    let samples = [
        None, Some(f64::NAN), Some(-0.0), Some(0.0), Some(0.04), Some(0.05),
        Some(0.15), Some(0.24), Some(0.25), Some(0.35), Some(0.015), Some(1.25), Some(f64::MAX),
    ];
    for a in samples {
        for b in samples {
            assert_eq!(format_1(a) == format_1(b), format_1_key(a) == format_1_key(b), "{a:?} vs {b:?}");
            assert_eq!(format_2(a) == format_2(b), format_2_key(a) == format_2_key(b), "{a:?} vs {b:?}");
            assert_eq!(format_alloc_mean(a) == format_alloc_mean(b), format_alloc_mean_key(a) == format_alloc_mean_key(b), "{a:?} vs {b:?}");
        }
    }
    assert_ne!(format_bytes_mb_key(None), format_bytes_mb_key(Some(0)));
    assert_eq!(format_bytes_mb_key(Some(140 << 20)), format_bytes_mb_key(Some((140 << 20) + 128)));
    assert_eq!(format_cache_pct(CacheCounts::new(90, 10)).1, format_cache_pct_key(CacheCounts::new(90, 10)).1);

    // Step seeded snapshots across 0.04 -> 0.05, 0.15 -> 0.24, and an earlier-sample sparkline edit
    // under strict memo verification so any key/string mismatch would panic immediately.
    let mk_snap = |input_ms: f64, stage_ms: f64, early_mb: u64| {
        let mut s = PanelSnapshot::default();
        s.window.latest_input_ms = Some(input_ms);
        s.window.latency.mean_ms = Some(stage_ms);
        s.window.mean_stages = Some(StageBreakdown {
            group_ms: [
                ("host", stage_ms), ("view", 0.0), ("layout", 0.0), ("text", 0.0),
                ("paint", 0.0), ("encodeSubmit", 0.0), ("pacing", 0.0), ("other", 0.0),
            ],
        });
        s.process.status = ProcessStatus::Available;
        s.process.samples = vec![
            MemoryPoint { at_ms: 0.0, resident_bytes: Some(early_mb << 20), heap_live_bytes: Some(64 << 20), ..MemoryPoint::default() },
            MemoryPoint { at_ms: 1_000.0, resident_bytes: Some(140 << 20), heap_live_bytes: Some(64 << 20), ..MemoryPoint::default() },
        ];
        std::rc::Rc::new(s)
    };

    let mut panel = PerfPanelState::default().with_layout(PerfLayout::BottomFull);
    panel.install_seeded(mk_snap(0.04, 0.04, 120));
    let mut rt = Runtime::new(
        ParityHarness { panel, rtl: false, auto_compact: true, viewport_override: None, close_hint: None },
        parity_view,
        (1_100.0, 680.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(rune::memo::MemoVerifyMode::STRICT);
    rt.frame(0.0);
    for (in_ms, stg_ms, early_mb) in [(0.05, 0.05, 120), (0.15, 0.15, 120), (0.24, 0.24, 150)] {
        rt.state.panel.install_seeded(mk_snap(in_ms, stg_ms, early_mb));
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        assert!(rt.stale_memo_reuses().is_empty());
    }
    rt.state.panel.close();
}