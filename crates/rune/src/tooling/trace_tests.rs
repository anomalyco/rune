use std::collections::HashSet;

use super::*;

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

#[test]
fn keyed_churn_prunes_dictionaries_and_never_reuses_retired_ids() {
    fn view(n: &u32, _: &mut Cx<u32>) -> El {
        let mut root = crate::col()
            .key("root")
            .size(100.0, 100.0)
            .child(crate::el().key("pinned").size(20.0, 20.0))
            .child(crate::el().key(format!("row-{n}")).size(20.0, 20.0));
        if (n / 20).is_multiple_of(2) {
            root = root.child(crate::el().key("toggle").size(20.0, 20.0));
        }
        root
    }

    let tmp = TempFile(std::env::temp_dir().join(format!("rune-trace-churn-{}.jsonl", std::process::id())));
    let mut rt = Runtime::new(0u32, view, (100.0, 100.0), Env { scale: 1.0, system_dark: true });
    let mut live_counts = Vec::new();
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);
        for n in 0..256u32 {
            rt.update(|state, _| *state = n);
            rt.frame(1.0 / 60.0);
            trace.frame(&mut rt, f64::from(n) * 1000.0 / 60.0, 0.0);
            let live = trace.states.len();
            assert_eq!(trace.ids.len(), live, "frame {n}: ids must track live elements");
            assert_eq!(trace.described.len(), live, "frame {n}: described must track live elements");
            live_counts.push(live);
        }
        // Let any exiting rows finish unmounting so only the final frame's live elements remain.
        rt.frame(2.0);
        trace.frame(&mut rt, 256.0 * 1000.0 / 60.0 + 2000.0, 0.0);
        assert_eq!(trace.states.len(), 4, "settled frame: root, pinned, row-255, toggle");
        assert_eq!(trace.ids.len(), 4, "settled frame: ids");
        assert_eq!(trace.described.len(), 4, "settled frame: described");
        live_counts.push(trace.states.len());
    }

    let text = std::fs::read_to_string(&tmp.0).unwrap();
    let frames: Vec<Value> = text.lines().skip(1).map(|line| rune_json::parse_owned(line).unwrap()).collect();
    assert_eq!(frames.len(), live_counts.len());

    let mut live = HashSet::new();
    let mut retired = HashSet::new();
    let mut described = HashSet::new();
    let mut toggle_ids = HashSet::new();
    for (n, line) in frames.iter().enumerate() {
        let mut frame_metas = HashSet::new();
        if let Some(metas) = line.get("m").and_then(Value::as_array) {
            for meta in metas {
                let id = meta["id"].as_u64().unwrap() as u32;
                assert!(!retired.contains(&id), "frame {n}: retired id {id} reused in m");
                assert!(frame_metas.insert(id), "frame {n}: duplicate id {id} in m");
                if let Some(pv) = meta.get("pv").and_then(Value::as_u64) {
                    assert!(!retired.contains(&(pv as u32)), "frame {n}: retired parent id {pv} in m");
                }
                if meta["nm"].as_str().is_some_and(|nm| nm.ends_with("toggle")) {
                    toggle_ids.insert(id);
                }
                described.insert(id);
            }
        }
        if let Some(elems) = line.get("e").and_then(Value::as_array) {
            for row in elems {
                let id = row[0].as_u64().unwrap() as u32;
                assert!(!retired.contains(&id), "frame {n}: retired id {id} reused in e");
                assert!(described.contains(&id), "frame {n}: id {id} emitted in e before m");
                live.insert(id);
            }
        }
        if let Some(gone) = line.get("g").and_then(Value::as_array) {
            for id in gone {
                let id = id.as_u64().unwrap() as u32;
                assert!(live.remove(&id), "frame {n}: id {id} in g was not live");
                assert!(retired.insert(id), "frame {n}: id {id} retired twice");
            }
        }
        assert_eq!(live.len(), live_counts[n], "frame {n}: live ids must match live elements");
    }
    assert!(live_counts.iter().copied().max().unwrap() < 32, "live element count must stay bounded");
    assert_eq!(toggle_ids.len(), 7, "remounted toggle must receive a fresh id each cycle, got {toggle_ids:?}");
    assert_eq!(retired.len(), 255 + toggle_ids.len() - 1);
    assert_eq!(live.len(), 4);
}

#[test]
fn trace_records_refresh_rate_changes_for_present_summary() {
    struct Presents(std::sync::Mutex<Vec<crate::frame::present_time::Presented>>);
    impl crate::frame::present_time::Source for Presents {
        fn take(&self, out: &mut Vec<crate::frame::present_time::Presented>) { out.append(&mut self.0.lock().unwrap()); }
    }
    let view = |_: &bool, _: &mut Cx<bool>| crate::el().key("box").size(20.0, 20.0);
    let mut rt = Runtime::new(false, view, (100.0, 100.0), Env { scale: 1.0, system_dark: true });
    let tmp = TempFile(std::env::temp_dir().join(format!("rune-trace-hz-{}.jsonl", std::process::id())));
    let start = crate::time::now();
    let source = std::sync::Arc::new(Presents(Default::default()));
    {
        let mut trace = Trace::open_clock(&tmp.0, rt.viewport, 60.0000024, 1.0, "wall");
        trace.record_presents(source.clone(), start);
        let steps = [
            (0.0, 20_000u64, Some(60.0000024)),
            (8.3, 28_333, Some(120.0000048)),
            (25.0, 45_000, Some(119.9999904)), // 16.667 ms gap: missed at 120 Hz, not at 60 Hz
            (33.3, 53_333, Some(120.0)),
        ];
        for (k, (t_ms, present_us, hz)) in steps.into_iter().enumerate() {
            rt.frame(1.0 / 120.0);
            let seq = k as u64 + 1;
            let timing = FrameTiming { target_ms: Some(t_ms), drawable: Some(seq), continuous: k > 0, hz };
            trace.frame_timed(&mut rt, t_ms, 0.0, timing);
            source.0.lock().unwrap().push((seq, Some(start + std::time::Duration::from_micros(present_us))));
        }
    }
    let text = std::fs::read_to_string(&tmp.0).unwrap();
    let frames: Vec<Value> = text.lines().skip(1).map(|l| rune_json::parse_owned(l).unwrap()).collect();
    assert!(frames[0].get("hz").is_none(), "unchanged rate is omitted: {}", frames[0]);
    assert_eq!(frames[1]["hz"].as_f64(), Some(120.0), "rate change is recorded on the frame where it settled");
    assert!(frames[2].get("hz").is_none(), "sub-0.01 Hz jitter does not repeat hz: {}", frames[2]);
    assert!(frames[3].get("hz").is_none(), "steady rate is omitted: {}", frames[3]);
    let summary = crate::frame::present_time::Summary::of_trace(&text).unwrap();
    assert_eq!((summary.hz, summary.frames, summary.presented, summary.missed), (120.0, 4, 4, 1));
    assert!(summary.to_string().contains("at 120 Hz") && summary.to_string().contains("1 missed (>12.50 ms)"), "{summary}");
}

#[test]
fn tree_json_emits_radius_matching_element_info() {
    let view = |_: &(), _: &mut Cx<()>| {
        crate::col().key("root").size(200.0, 200.0).children([
            crate::el().key("sharp").size(40.0, 40.0),
            crate::el().key("pill").size(80.0, 32.0).radius(12.5),
        ])
    };
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let tree = tree_json(&rt, 0.0);
    let tree_els = tree["elements"].as_array().unwrap();
    for (key, expected) in [("sharp", 0.0), ("pill", 12.5)] {
        let info = els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
        assert_eq!(info.radius, expected);
        let node = tree_els.iter().find(|e| e["key"].as_str() == Some(key)).unwrap();
        assert_eq!(node["radius"], rune_json::json!(expected), "{key} radius in --tree: {node}");
    }
}

#[test]
fn element_info_and_tree_report_resolved_text_style_and_fallbacks() {
    const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");
    let edit_filled = crate::TextEdit::new("hello\nworld");
    let mut edit_secret = crate::TextEdit::new("top-secret-password");
    edit_secret.set_secure(true);
    type State = (crate::TextEdit, crate::TextEdit);
    fn view((edit_filled, edit_secret): &State, _: &mut Cx<State>) -> El {
        let named_hit = crate::TextStyle::new(15.0, 600.0)
            .family(crate::Family::Named("MissingFont, IBM Plex Mono"))
            .lh(22.5)
            .tracking(0.45)
            .italic();
        let named_miss = crate::TextStyle::new(16.0, 400.0)
            .family(crate::Family::Named("MissingFontOnly"));
        let empty_hit = crate::TextStyle::new(14.0, 500.0)
            .family(crate::Family::Named("MissingFont, IBM Plex Mono"));
        let empty_miss = crate::TextStyle::new(12.0, 400.0)
            .family(crate::Family::Named("MissingFontOnly"));
        let rich_style = crate::TextStyle::new(13.0, 500.0).mono().tracking(-0.25);
        let input_style = crate::TextStyle::new(14.0, 400.0).family(crate::Family::Named("MissingFont, IBM Plex Mono"));
        let secret_style = crate::TextStyle::new(13.0, 400.0).family(crate::Family::Named("MissingFont, IBM Plex Mono"));
        crate::col().key("root").size(400.0, 400.0).children([
            crate::el().key("plain-box").size(30.0, 20.0).radius(6.0),
            crate::text("Hit").key("named-hit").font(named_hit),
            crate::text("Fallback").key("named-miss").font(named_miss),
            crate::text("").key("empty-hit").font(empty_hit),
            crate::text("").key("empty-miss").font(empty_miss),
            crate::rich("Rich span", vec![crate::Span::new(0, 4)]).key("rich-node").font(rich_style),
            crate::text_input(edit_filled, input_style).key("para-input").dir_by_paragraph(),
            crate::text_input(edit_secret, secret_style).key("secret-input"),
        ])
    }
    let text = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text((edit_filled, edit_secret), view, (400.0, 400.0), Env::new(true, 1.0), text);
    rt.frame(0.0);

    let els = rt.elements();
    let tree = tree_json(&rt, 0.0);
    let tree_els = tree["elements"].as_array().unwrap();
    let el = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key}"));
    let json_el = |key: &str| tree_els.iter().find(|e| e["key"].as_str() == Some(key)).unwrap_or_else(|| panic!("missing json {key}"));

    // Non-text element has text_style: None and omits textStyle in --tree.
    assert_eq!(el("plain-box").text_style, None);
    assert!(json_el("plain-box").get("textStyle").is_none(), "non-text must omit textStyle: {}", json_el("plain-box"));
    assert_eq!(json_el("plain-box")["radius"], rune_json::json!(6.0));

    // MissingFont, IBM Plex Mono resolves to IBM Plex Mono; explicit line_height, tracking, italic match.
    assert_eq!(
        el("named-hit").text_style,
        Some(crate::ResolvedTextStyle {
            family: Some("IBM Plex Mono".into()),
            size: 15.0,
            weight: 600.0,
            line_height: 22.5,
            tracking: 0.45,
            italic: true,
        }),
    );
    assert_eq!(
        json_el("named-hit")["textStyle"],
        rune_json::json!({
            "size": 15.0,
            "weight": 600.0,
            "lineHeight": 22.5,
            "tracking": 0.45,
            "italic": true,
            "family": "IBM Plex Mono",
        }),
    );

    // MissingFontOnly falls back to sans slot (Inter); auto line_height = 1.25 * size = 20.0.
    assert_eq!(
        el("named-miss").text_style,
        Some(crate::ResolvedTextStyle {
            family: Some("Inter".into()),
            size: 16.0,
            weight: 400.0,
            line_height: 20.0,
            tracking: 0.0,
            italic: false,
        }),
    );
    assert_eq!(
        json_el("named-miss")["textStyle"],
        rune_json::json!({
            "size": 16.0,
            "weight": 400.0,
            "lineHeight": 20.0,
            "tracking": 0.0,
            "italic": false,
            "family": "Inter",
        }),
    );

    // Empty text still resolves family via the fallback stack.
    assert_eq!(el("empty-hit").text_style.as_ref().and_then(|s| s.family.as_deref()), Some("IBM Plex Mono"));
    assert_eq!(json_el("empty-hit")["textStyle"]["family"], "IBM Plex Mono");
    assert_eq!(el("empty-miss").text_style.as_ref().and_then(|s| s.family.as_deref()), Some("Inter"));
    assert_eq!(json_el("empty-miss")["textStyle"]["family"], "Inter");

    // Rich text and by-paragraph text_input report resolved text style.
    assert_eq!(el("rich-node").text_style.as_ref().and_then(|s| s.family.as_deref()), Some("IBM Plex Mono"));
    assert_eq!(json_el("rich-node")["textStyle"]["tracking"], -0.25);
    assert_eq!(el("para-input").text_style.as_ref().and_then(|s| s.family.as_deref()), Some("IBM Plex Mono"));
    assert_eq!(json_el("para-input")["textStyle"]["family"], "IBM Plex Mono");

    // Secure text_input resolves family without leaking plaintext.
    assert_eq!(el("secret-input").text, None);
    assert_eq!(el("secret-input").text_style.as_ref().and_then(|s| s.family.as_deref()), Some("IBM Plex Mono"));
    assert_eq!(json_el("secret-input")["textStyle"]["family"], "IBM Plex Mono");
    assert!(!tree.to_string().contains("top-secret-password"));
}

#[test]
fn trace_records_matched_handover_with_ids_and_rects() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let card = |w: f32, h: f32| {
            crate::el().key("card").matched("card").size(w, h).fill(crate::Color::WHITE)
        };
        let mut root = crate::el().key("root").size(400.0, 300.0);
        if *open {
            root = root.child(card(160.0, 80.0).absolute(120.0, 20.0));
        } else {
            root = root.child(crate::el().key("board").size(400.0, 300.0).child(card(100.0, 50.0).absolute(40.0, 40.0)));
        }
        root
    }

    let tmp = TempFile(std::env::temp_dir().join(format!("rune-trace-handover-{}.jsonl", std::process::id())));
    let mut rt = Runtime::new(false, view, (400.0, 300.0), Env { scale: 1.0, system_dark: true });
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 120.0, 1.0);
        trace.all = true;
        rt.frame(0.0);
        trace.frame(&mut rt, 0.0, 0.0);
        rt.frame(1.0 / 120.0);
        trace.frame(&mut rt, 1000.0 / 120.0, 0.0);
        rt.update(|open, _| *open = true);
        rt.frame(1.0 / 120.0);
        trace.frame(&mut rt, 2000.0 / 120.0, 0.0);
        rt.frame(1.0 / 120.0);
        trace.frame(&mut rt, 3000.0 / 120.0, 0.0);
    }

    let text = std::fs::read_to_string(&tmp.0).unwrap();
    let frames: Vec<Value> = text.lines().skip(1).map(|l| rune_json::parse_owned(l).unwrap()).collect();
    assert!(frames[0].get("handover").is_none());
    assert!(frames[1].get("handover").is_none());
    assert!(frames[3].get("handover").is_none());
    let hos = frames[2].get("handover").and_then(Value::as_array).expect("handover recorded on frame 2");
    assert_eq!(hos.len(), 1);
    let from_id = hos[0]["from"].as_u64().expect("from id");
    let to_id = hos[0]["to"].as_u64().expect("to id");
    assert_ne!(from_id, to_id);
    let gone: Vec<u64> = frames[2]["g"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let born: Vec<u64> = frames[2]["m"].as_array().unwrap().iter().map(|v| v["id"].as_u64().unwrap()).collect();
    assert!(gone.contains(&from_id), "from_id {from_id} must be in g: {gone:?}");
    assert!(born.contains(&to_id), "to_id {to_id} must be in m: {born:?}");
    assert_eq!(hos[0]["from_rect"].as_array().unwrap().len(), 4);
    assert_eq!(hos[0]["to_rect"].as_array().unwrap().len(), 4);
}

#[test]
fn tree_json_emits_material_fallback_only_when_exceeding_cap() {
    let view = |_: &(), _: &mut Cx<()>| {
        crate::el().key("root").size(240.0, 120.0)
            .children((0..crate::MAX_NATIVE_MATERIALS + 1).map(|k| {
                crate::el()
                    .key(format!("mat-{k}"))
                    .absolute(k as f32 * 30.0, 0.0)
                    .size(24.0, 24.0)
                    .system_material(if k == 0 { crate::SystemMaterial::Sidebar } else { crate::SystemMaterial::Glass })
            }))
            .child(
                crate::el()
                    .key("mat-dim")
                    .absolute(180.0, 0.0)
                    .size(24.0, 24.0)
                    .dim(0.0)
                    .system_material(crate::SystemMaterial::Popover),
            )
    };
    let mut rt = Runtime::new((), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = tree_json(&rt, 0.0);
    let tree_els = tree["elements"].as_array().unwrap();
    let find_json = |key: &str| tree_els.iter().find(|e| e["key"].as_str() == Some(key)).unwrap();
    for k in 0..crate::MAX_NATIVE_MATERIALS {
        let node = find_json(&format!("mat-{k}"));
        assert!(node.get("materialFallback").is_none(), "mat-{k} within cap must omit materialFallback: {node}");
    }
    assert_eq!(find_json("mat-4")["materialFallback"], rune_json::json!(true));
    assert!(find_json("mat-dim").get("materialFallback").is_none(), "dimmed material must omit materialFallback");

    // Raising the cap clears materialFallback from --tree on the next frame.
    rt.set_max_native_materials(6);
    rt.frame(0.0);
    let raised = tree_json(&rt, 0.0);
    let raised_els = raised["elements"].as_array().unwrap();
    let fifth = raised_els.iter().find(|e| e["key"].as_str() == Some("mat-4")).unwrap();
    assert!(fifth.get("materialFallback").is_none(), "mat-4 within raised cap must omit materialFallback: {fifth}");
}

#[test]
fn tree_json_emits_description_and_border_color_when_present() {
    const ACCENT: crate::Color = crate::Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 };
    let view = |_: &(), _: &mut Cx<()>| {
        crate::col().key("root").size(240.0, 120.0)
            .child(crate::el().key("plain").size(40.0, 20.0))
            .child(crate::el().key("described").size(40.0, 20.0).description("2 running").help("Tooltip"))
            .child(crate::el().key("empty-desc").size(40.0, 20.0).description(""))
            .child(crate::el().key("bordered").size(40.0, 20.0).border(1.5, ACCENT))
    };
    let mut rt = Runtime::new((), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = tree_json(&rt, 0.0);
    let tree_els = tree["elements"].as_array().unwrap();
    let find_json = |key: &str| tree_els.iter().find(|e| e["key"].as_str() == Some(key)).unwrap();

    assert!(find_json("plain").get("description").is_none());
    assert!(find_json("plain").get("borderColor").is_none());
    assert_eq!(find_json("described")["description"], rune_json::json!("2 running"));
    assert_eq!(find_json("described")["help"], rune_json::json!("Tooltip"));
    assert!(find_json("empty-desc").get("description").is_none(), "empty description must omit JSON field");
    assert_eq!(find_json("bordered")["borderColor"], rune_json::json!(ACCENT.hex()));
}

#[test]
fn tree_json_emits_layer_opacity_matching_element_info() {
    let view = |_: &(), _: &mut Cx<()>| {
        crate::col().key("root").size(240.0, 160.0)
            .child(crate::el().key("plain").size(40.0, 20.0))
            .child(
                crate::col().key("box").size(100.0, 40.0).layer_opacity(0.65)
                    .child(crate::text("Hi").key("label"))
                    .child(crate::el().key("nested").size(40.0, 20.0).layer_opacity(0.5)),
            )
            .child(crate::el().key("both").size(40.0, 20.0).opacity(0.8).layer_opacity(0.65))
            .child(crate::el().key("zero").size(40.0, 20.0).layer_opacity(0.0))
    };
    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = tree_json(&rt, 0.0);
    let tree_els = tree["elements"].as_array().unwrap();
    let find_json = |key: &str| tree_els.iter().find(|e| e["key"].as_str() == Some(key)).unwrap();

    assert_eq!(find_json("plain")["opacity"], rune_json::json!(1.0));
    assert_eq!(find_json("plain")["layerOpacity"], rune_json::json!(1.0));
    assert_eq!(find_json("box")["opacity"], rune_json::json!(1.0));
    assert_eq!(find_json("box")["layerOpacity"], rune_json::json!(0.65));
    assert_eq!(find_json("label")["opacity"], rune_json::json!(1.0));
    assert_eq!(find_json("label")["layerOpacity"], rune_json::json!(0.65));
    assert_eq!(find_json("nested")["layerOpacity"], rune_json::json!(0.325));
    assert_eq!(find_json("both")["layerOpacity"], rune_json::json!(0.65));
    assert_eq!(find_json("zero")["opacity"], rune_json::json!(1.0));
    assert_eq!(find_json("zero")["layerOpacity"], rune_json::json!(0.0));
}

#[test]
fn tree_json_emits_backdrop_blur_stuck_and_shadows_matching_presented_state() {
    const DROP: crate::Shadow = crate::Shadow {
        x: 0.0,
        y: 4.0,
        blur: 12.0,
        spread: 0.0,
        color: crate::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.4 },
        inset: false,
    };
    const RING: crate::Shadow = crate::Shadow {
        x: 0.0,
        y: 1.0,
        blur: 0.0,
        spread: 0.5,
        color: crate::Color { r: 1.0, g: 0.0, b: 0.0, a: 0.5 },
        inset: true,
    };
    let view = |_: &(), _: &mut Cx<()>| {
        let bar = crate::row().key("bar").w_full().h(54.0).fill(crate::Color::WHITE)
            .backdrop_blur(24.0)
            .sticky_top(0.0)
            .stuck_shadow(DROP);
        crate::col().key("scroll").size(300.0, 200.0).scroll(crate::ScrollSpec::default())
            .child(
                crate::col().w_full()
                    .child(bar)
                    .child(crate::el().key("plain").w_full().h(40.0))
                    .child(crate::el().key("ringed").w_full().h(40.0).box_shadow(RING))
                    .child(crate::el().key("body").w_full().h(800.0)),
            )
    };
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let find_in = |tree: &Value, key: &str| {
        tree["elements"].as_array().unwrap().iter().find(|e| e["key"].as_str() == Some(key)).unwrap().clone()
    };

    // At rest: plain has backdropBlur 0 and omits stuck/shadows; bar has backdropBlur 24 and omits stuck/shadows.
    let tree = tree_json(&rt, 0.0);
    let plain = find_in(&tree, "plain");
    assert_eq!(plain["blur"], rune_json::json!(0.0));
    assert_eq!(plain["backdropBlur"], rune_json::json!(0.0));
    assert!(plain.get("stuck").is_none());
    assert!(plain.get("stuckXy").is_none());
    assert!(plain.get("shadows").is_none());

    let bar_rest = find_in(&tree, "bar");
    assert_eq!(bar_rest["blur"], rune_json::json!(0.0));
    assert_eq!(bar_rest["backdropBlur"], rune_json::json!(24.0));
    assert!(bar_rest.get("stuck").is_none());
    assert!(bar_rest.get("stuckXy").is_none());
    assert!(bar_rest.get("shadows").is_none());

    let ringed = find_in(&tree, "ringed");
    assert_eq!(ringed["shadows"], rune_json::json!([{
        "x": 0.0, "y": 1.0, "blur": 0.0, "spread": 0.5, "color": RING.color.hex(), "inset": true,
    }]));

    // Halfway through the 8pt sticky shadow ramp: stuck is 4 and shadow alpha is halved.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 4.0));
    rt.frame(1.0 / 120.0);
    let tree_half = tree_json(&rt, 0.01);
    let bar_half = find_in(&tree_half, "bar");
    assert_eq!(bar_half["stuck"], rune_json::json!(4.0));
    assert_eq!(bar_half["stuckXy"], rune_json::json!([0.0, 4.0]));
    assert_eq!(bar_half["backdropBlur"], rune_json::json!(24.0));
    assert_eq!(bar_half["shadows"], rune_json::json!([{
        "x": 0.0, "y": 4.0, "blur": 12.0, "spread": 0.0,
        "color": DROP.color.alpha(DROP.color.a * 0.5).hex(), "inset": false,
    }]));

    // Fully stuck at 60pt: stuck is 60 and shadow is at full alpha.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 60.0));
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let tree_full = tree_json(&rt, 0.05);
    let bar_full = find_in(&tree_full, "bar");
    assert_eq!(bar_full["stuck"], rune_json::json!(60.0));
    assert_eq!(bar_full["stuckXy"], rune_json::json!([0.0, 60.0]));
    assert_eq!(bar_full["backdropBlur"], rune_json::json!(24.0));
    assert_eq!(bar_full["shadows"], rune_json::json!([{
        "x": 0.0, "y": 4.0, "blur": 12.0, "spread": 0.0,
        "color": DROP.color.hex(), "inset": false,
    }]));

    // Under Reduce Transparency, backdropBlur reports 0.0 while stuck and shadows stay intact.
    rt.set_system_reduced_transparency(true);
    rt.frame(0.0);
    let tree_rt = tree_json(&rt, 0.06);
    let bar_rt = find_in(&tree_rt, "bar");
    assert_eq!(bar_rt["backdropBlur"], rune_json::json!(0.0));
    assert_eq!(bar_rt["stuck"], rune_json::json!(60.0));
    assert_eq!(bar_rt["stuckXy"], rune_json::json!([0.0, 60.0]));
    assert_eq!(bar_rt["shadows"].as_array().unwrap().len(), 1);
}

#[test]
fn tree_json_emits_stuck_xy_for_two_axis_and_sticky_right() {
    let view = |_: &(), _: &mut Cx<()>| {
        crate::col().key("scroll").size(200.0, 120.0)
            .scroll(crate::ScrollSpec { stick_bottom: false }).scroll_xy()
            .child(
                crate::col().size(500.0, 400.0)
                    .child(crate::el().key("corner").absolute(440.0, 0.0).size(60.0, 24.0).sticky_top(0.0).sticky_right(0.0)),
            )
    };
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let find_in = |tree: &rune_json::Value, key: &str| {
        tree["elements"].as_array().unwrap().iter().find(|e| e["key"].as_str() == Some(key)).unwrap().clone()
    };

    // Horizontal-only stuck at scroll (150, 0): corner shifts -150 horizontally, 0 vertically.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 150.0, 0.0));
    rt.frame(0.0);
    let h_only = find_in(&tree_json(&rt, 0.01), "corner");
    assert_eq!(h_only["stuck"], rune_json::json!(-150.0));
    assert_eq!(h_only["stuckXy"], rune_json::json!([-150.0, 0.0]));

    // Both axes stuck at scroll (150, 40): stuck reports dy (40), stuckXy reports [-150, 40].
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 150.0, 40.0));
    rt.frame(0.0);
    let both = find_in(&tree_json(&rt, 0.02), "corner");
    assert_eq!(both["stuck"], rune_json::json!(40.0));
    assert_eq!(both["stuckXy"], rune_json::json!([-150.0, 40.0]));

    // At rest (scroll 300, 0): both stuck and stuckXy are omitted.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 300.0, 0.0));
    rt.frame(0.0);
    let rest = find_in(&tree_json(&rt, 0.03), "corner");
    assert!(rest.get("stuck").is_none());
    assert!(rest.get("stuckXy").is_none());
}

#[test]
fn tree_json_reports_the_pointer_and_the_cursor_on_the_element_it_is_read_from() {
    use crate::Cursor;
    let view = |_: &(), _: &mut Cx<()>| {
        crate::col().key("root").size(200.0, 200.0).children([
            crate::el().key("handle").size(200.0, 40.0).hit().cursor(Cursor::ResizeColumn),
            crate::el().key("button").size(200.0, 40.0).on_press(|_: &mut ()| {}),
        ])
    };
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let cursor_of = |tree: &rune_json::Value, key: &str| {
        tree["elements"].as_array().unwrap().iter().find(|e| e["key"].as_str() == Some(key)).unwrap()["cursor"].clone()
    };
    // Before the pointer has been anywhere there is nothing to say.
    let tree = tree_json(&rt, 0.0);
    assert!(tree.get("pointer").is_none(), "{}", tree["pointer"]);

    rt.pointer_move(100.0, 20.0);
    let tree = tree_json(&rt, 0.0);
    assert_eq!(tree["pointer"]["cursor"], "col-resize");
    assert_eq!(tree["pointer"]["at"], rune_json::json!([100.0, 20.0]));
    assert_eq!(cursor_of(&tree, "handle"), "col-resize");
    assert!(cursor_of(&tree, "button").is_null(), "only the element under the pointer carries it");

    // An element with no cursor of its own, under no ancestor that sets one, reports the arrow.
    rt.pointer_move(100.0, 60.0);
    let tree = tree_json(&rt, 0.0);
    assert_eq!(tree["pointer"]["cursor"], "default");
    assert_eq!(cursor_of(&tree, "button"), "default");
    assert!(cursor_of(&tree, "handle").is_null());
}

/// A sink that holds every write until its gate opens, as a disk that stalls does, and says which
/// thread wrote each piece.
#[cfg(not(target_arch = "wasm32"))]
struct GatedSink {
    gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    #[allow(clippy::type_complexity)]
    written: std::sync::Arc<std::sync::Mutex<Vec<(std::thread::ThreadId, Vec<u8>)>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl std::io::Write for GatedSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let (open, opened) = &*self.gate;
        let mut open = open.lock().unwrap();
        while !*open {
            open = opened.wait(open).unwrap();
        }
        self.written.lock().unwrap().push((std::thread::current().id(), buf.to_vec()));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn trace_lines_are_written_by_another_thread_and_a_stalled_disk_holds_no_frame() {
    use std::io::Write;
    let gate = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let out = TraceOut::new(GatedSink { gate: gate.clone(), written: written.clone() });

    // The frames' thread: three lines while the sink can write nothing. A writer that wrote on
    // this thread would never answer; the test then opens the gate and fails instead of hanging.
    let (wrote, frames_done) = std::sync::mpsc::channel();
    let frames = std::thread::spawn(move || {
        let mut out = out;
        for k in 0..3 {
            writeln!(out, r#"{{"t":{k},"n":{}}}"#, k + 1).unwrap();
        }
        wrote.send(std::thread::current().id()).unwrap();
        out
    });
    let frames_thread = frames_done.recv_timeout(std::time::Duration::from_secs(10));
    let stalled = written.lock().unwrap().len();
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    let mut out = frames.join().unwrap();
    let frames_thread = frames_thread.expect("three lines were handed over while the sink was stalled");
    assert_eq!(stalled, 0, "nothing can have reached a stalled sink");

    out.flush().unwrap();
    let written = written.lock().unwrap();
    let text: Vec<u8> = written.iter().flat_map(|(_, bytes)| bytes.clone()).collect();
    assert_eq!(String::from_utf8(text).unwrap(), "{\"t\":0,\"n\":1}\n{\"t\":1,\"n\":2}\n{\"t\":2,\"n\":3}\n");
    assert_eq!(written.len(), 3, "one write a line, whole lines");
    assert!(written.iter().all(|(thread, _)| *thread != frames_thread && *thread != std::thread::current().id()), "the sink is written by the writer's own thread");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn trace_file_holds_every_line_after_a_flush_and_after_the_drop() {
    use std::io::Write;
    let tmp = TempFile(std::env::temp_dir().join(format!("rune-trace-out-{}.jsonl", std::process::id())));
    let mut out = TraceOut::new(std::fs::File::create(&tmp.0).unwrap());
    writeln!(out, "first").unwrap();
    out.flush().unwrap();
    assert_eq!(std::fs::read_to_string(&tmp.0).unwrap(), "first\n", "a flush waits for the file");
    writeln!(out, "second").unwrap();
    write!(out, "an unfinished line").unwrap();
    drop(out);
    assert_eq!(std::fs::read_to_string(&tmp.0).unwrap(), "first\nsecond\nan unfinished line", "the drop writes what is left and waits for it");
}

#[test]
fn settled_trace_file_holds_every_frame_while_the_trace_is_still_open() {
    // A `--frames` run ends by a fast exit that drops nothing: the settle is its last chance.
    let view = |_: &bool, _: &mut Cx<bool>| crate::el().key("box").size(20.0, 20.0);
    let mut rt = Runtime::new(false, view, (100.0, 100.0), Env { scale: 1.0, system_dark: true });
    let tmp = TempFile(std::env::temp_dir().join(format!("rune-trace-settled-{}.jsonl", std::process::id())));
    let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);
    for n in 0..40u32 {
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, f64::from(n) * 1000.0 / 60.0, 0.0);
    }
    trace.settle_presents(std::time::Duration::ZERO);
    let text = std::fs::read_to_string(&tmp.0).unwrap();
    assert_eq!(text.lines().count(), 41, "the header and all forty frames, before the trace is dropped");
    assert!(text.ends_with('\n'), "whole lines");
    drop(trace);
}

#[test]
fn tree_json_emits_text_size_truncation_and_clips_matching_element_info() {
    struct State {
        show_wipe: bool,
        plain_edit: crate::TextEdit,
        secret_edit: crate::TextEdit,
    }
    let view = |s: &State, _: &mut Cx<State>| {
        let style = crate::TextStyle::new(13.0, 400.0);
        let mut root = crate::col().key("root").size(320.0, 320.0).gap(4.0)
            .child(crate::el().key("plain").size(40.0, 20.0))
            .child(crate::text("Plain label").key("untruncated").font(style))
            .child(crate::text("A synthetic long label that must truncate").key("cut").w(24.0).font(style).truncate())
            .child(crate::text("Short").key("trunc-fit").w(200.0).font(style).truncate())
            .child(crate::text("A synthetic long label that must fade").key("fade-cut").w(24.0).font(style).truncate_fade())
            .child(crate::text("Short").key("fade-fit").w(200.0).font(style).truncate_fade())
            .child(crate::col().w(60.0).child(crate::text("One two three four five six seven eight").key("clamped-cut").font(style).wrap().max_lines(2)))
            .child(crate::col().w(200.0).child(crate::text("Short line").key("clamped-fit").font(style).wrap().max_lines(2)))
            .child(crate::text_input(&s.plain_edit, style).key("plain-input").size(120.0, 24.0))
            .child(crate::text("top-secret-value-long").key("secure-text").w(24.0).font(style).secure().truncate())
            .child(crate::text_input(&s.secret_edit, style).key("secure-input").size(40.0, 24.0))
            .child(crate::el().key("soft").size(24.0, 24.0).clip_soft(2.0).child(crate::el().size(40.0, 40.0)))
            .child(crate::el().key("rounded").size(24.0, 24.0).clip_rounded(4.0).child(crate::el().size(40.0, 40.0)))
            .child(crate::el().key("corners").size(24.0, 24.0).clip_corners([4.0, 2.0, 4.0, 2.0]).child(crate::el().size(40.0, 40.0)))
            .child(crate::el().key("fade").size(24.0, 24.0).clip_fade(2.0, 0.0, 2.0, 0.0).child(crate::el().size(40.0, 40.0)))
            .child(crate::el().key("scroll").size(40.0, 24.0).scroll(crate::ScrollSpec::default()));
        if s.show_wipe {
            root = root.child(
                crate::el().key("wipe").absolute(200.0, 10.0).size(60.0, 30.0).transition(crate::Transition::reveal(crate::Edge::Top)),
            );
        }
        root
    };

    for scale in [1.0f32, 2.0] {
        let mut secret_edit = crate::TextEdit::new("super-secret-password");
        secret_edit.set_secure(true);
        let mut rt = Runtime::new(
            State { show_wipe: false, plain_edit: crate::TextEdit::new("hello"), secret_edit },
            view,
            (320.0, 320.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        rt.update(|s, tx| { s.show_wipe = true; tx.animated(); });
        rt.frame(1.0 / 60.0);

        let els = rt.elements();
        let tree = tree_json(&rt, 1.0 / 60.0);
        let tree_els = tree["elements"].as_array().unwrap();
        let info = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing info {key}"));
        let json_el = |key: &str| tree_els.iter().find(|e| e["key"].as_str() == Some(key)).unwrap_or_else(|| panic!("missing json {key}"));

        // Plain element omits all four fields and keeps defaults untouched.
        let plain = json_el("plain");
        assert!(plain.get("textSize").is_none(), "scale={scale}: {plain}");
        assert!(plain.get("truncate").is_none(), "scale={scale}: {plain}");
        assert!(plain.get("textCut").is_none(), "scale={scale}: {plain}");
        assert!(plain.get("clips").is_none(), "scale={scale}: {plain}");
        assert_eq!(plain["opacity"], rune_json::json!(1.0));
        assert_eq!(plain["layerOpacity"], rune_json::json!(1.0));
        assert_eq!(plain["radius"], rune_json::json!(0.0));

        // Untruncated text and plain text_input emit textSize matching ElementInfo, omit truncate/textCut/clips.
        for key in ["untruncated", "plain-input"] {
            let e = info(key);
            let node = json_el(key);
            let expected = e.text_size.expect("text_size").map(r2);
            assert_eq!(node["textSize"], rune_json::json!(expected), "scale={scale} {key}: {node}");
            assert!(node.get("truncate").is_none(), "scale={scale} {key}: {node}");
            assert!(node.get("textCut").is_none(), "scale={scale} {key}: {node}");
            assert!(node.get("clips").is_none(), "scale={scale} {key}: {node}");
        }

        // Truncated text that is cut emits textSize, truncate: true, and textCut: true.
        for key in ["cut", "fade-cut", "clamped-cut"] {
            let e = info(key);
            let node = json_el(key);
            assert!(e.truncate && e.text_cut);
            let expected = e.text_size.expect("text_size").map(r2);
            assert_eq!(node["textSize"], rune_json::json!(expected), "scale={scale} {key}: {node}");
            assert_eq!(node["truncate"], rune_json::json!(true), "scale={scale} {key}: {node}");
            assert_eq!(node["textCut"], rune_json::json!(true), "scale={scale} {key}: {node}");
        }

        // Truncated text that fits emits textSize and truncate: true, and omits textCut.
        for key in ["trunc-fit", "fade-fit", "clamped-fit"] {
            let e = info(key);
            let node = json_el(key);
            assert!(e.truncate && !e.text_cut);
            let expected = e.text_size.expect("text_size").map(r2);
            assert_eq!(node["textSize"], rune_json::json!(expected), "scale={scale} {key}: {node}");
            assert_eq!(node["truncate"], rune_json::json!(true), "scale={scale} {key}: {node}");
            assert!(node.get("textCut").is_none(), "scale={scale} {key}: {node}");
        }

        // Secure text and secure input never expose textSize or textCut.
        let sec_text = json_el("secure-text");
        assert_eq!(sec_text["secure"], rune_json::json!(true));
        assert!(sec_text.get("textSize").is_none(), "scale={scale} secure-text must omit textSize: {sec_text}");
        assert!(sec_text.get("textCut").is_none(), "scale={scale} secure-text must omit textCut: {sec_text}");
        assert_eq!(sec_text["truncate"], rune_json::json!(true), "scale={scale} secure-text keeps authored truncate");

        let sec_input = json_el("secure-input");
        assert_eq!(sec_input["secure"], rune_json::json!(true));
        assert!(sec_input.get("textSize").is_none(), "scale={scale} secure-input must omit textSize: {sec_input}");
        assert!(sec_input.get("textCut").is_none(), "scale={scale} secure-input must omit textCut: {sec_input}");
        assert!(sec_input.get("truncate").is_none(), "scale={scale} secure-input: {sec_input}");

        // Visual clip containers emit clips: true matching ElementInfo::clips.
        for key in ["soft", "rounded", "corners", "fade", "scroll", "wipe"] {
            let e = info(key);
            let node = json_el(key);
            assert!(e.clips, "scale={scale} {key} should clip");
            assert_eq!(node["clips"], rune_json::json!(true), "scale={scale} {key}: {node}");
            assert!(node.get("textSize").is_none(), "scale={scale} {key}: {node}");
            assert!(node.get("truncate").is_none(), "scale={scale} {key}: {node}");
            assert!(node.get("textCut").is_none(), "scale={scale} {key}: {node}");
        }
    }
}
#[test]
fn tree_json_emits_busy_only_when_true() {
    fn find_a11y<'a>(v: &'a rune_json::Value, key: &str) -> Option<&'a rune_json::Value> {
        if v["key"] == key { return Some(v); }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    let view = |busy: &bool, _: &mut Cx<bool>| {
        crate::col().key("root").size(240.0, 120.0)
            .child(crate::el().key("plain").role("list").label("Plain").size(40.0, 20.0).child(crate::text("a")))
            .child(crate::el().key("not-busy").role("list").label("Idle").busy(false).size(40.0, 20.0).child(crate::text("b")))
            .child(crate::el().key("busy-list").role("list").label("Items").busy(*busy).size(40.0, 20.0).child(crate::text("c")))
    };

    let mut rt = Runtime::new(true, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = tree_json(&rt, 0.0);
    let tree_els = tree["elements"].as_array().unwrap();
    let find_el = |key: &str| tree_els.iter().find(|e| e["key"].as_str() == Some(key)).unwrap();

    assert!(find_el("plain").get("busy").is_none());
    assert!(find_el("not-busy").get("busy").is_none());
    assert_eq!(find_el("busy-list")["busy"], rune_json::json!(true));

    assert!(find_a11y(&tree["accessibility"], "plain").unwrap().get("states").is_none());
    assert!(find_a11y(&tree["accessibility"], "not-busy").unwrap().get("states").is_none());
    assert_eq!(find_a11y(&tree["accessibility"], "busy-list").unwrap()["states"], rune_json::json!(["busy"]));

    rt.update(|busy, _| *busy = false);
    rt.frame(1.0 / 60.0);
    let tree = tree_json(&rt, 1.0 / 60.0);
    let tree_els = tree["elements"].as_array().unwrap();
    let cleared = tree_els.iter().find(|e| e["key"].as_str() == Some("busy-list")).unwrap();
    assert!(cleared.get("busy").is_none(), "cleared busy must omit busy in --tree elements: {cleared}");
    assert!(find_a11y(&tree["accessibility"], "busy-list").unwrap().get("states").is_none());
}

#[test]
fn tree_json_emits_ink_bounds_for_non_empty_unsecured_text_only() {
    struct State {
        plain: crate::TextEdit,
        empty: crate::TextEdit,
        secret: crate::TextEdit,
    }
    let view = |s: &State, _: &mut Cx<State>| {
        let style = crate::TextStyle::new(14.0, 400.0).lh(20.0);
        crate::col().key("root").size(320.0, 640.0).gap(4.0)
            .child(crate::el().key("plain").size(40.0, 20.0))
            .child(crate::row().key("wrapper").size(120.0, 40.0).child(crate::el().size(20.0, 10.0)))
            .child(crate::text("").key("empty-text").size(120.0, 24.0).font(style))
            .child(crate::text("Hi").key("start").size(200.0, 60.0).font(style))
            .child(
                crate::text("Hi")
                    .key("center")
                    .size(200.0, 60.0)
                    .font(style)
                    .align(crate::Align::Center)
                    .align_y(crate::Align::Center),
            )
            .child(
                crate::text("Hi")
                    .key("end")
                    .size(200.0, 60.0)
                    .font(style)
                    .align(crate::Align::End)
                    .align_y(crate::Align::End),
            )
            .child(
                crate::text("Hi")
                    .key("padded")
                    .size(200.0, 60.0)
                    .pl(36.0)
                    .pr(8.0)
                    .pt(12.0)
                    .pb(4.0)
                    .font(style),
            )
            .child(
                crate::text("Alpha beta parameterization")
                    .key("wrapped-center")
                    .size(150.0, 100.0)
                    .font(style)
                    .wrap()
                    .align(crate::Align::Center)
                    .align_y(crate::Align::Center),
            )
            .child(
                crate::text_input(&s.plain, style)
                    .key("input")
                    .size(160.0, 48.0)
                    .px(10.0)
                    .single_line()
                    .align_y(crate::Align::Center),
            )
            .child(crate::text_input(&s.empty, style).key("empty-input").size(160.0, 28.0))
            .child(crate::text("top-secret").key("secure-text").size(120.0, 24.0).font(style).secure())
            .child(crate::text_input(&s.secret, style).key("secure-input").size(120.0, 24.0))
    };
    let read_rect = |v: &rune_json::Value, field: &str| -> [f64; 4] {
        let a = v[field].as_array().unwrap_or_else(|| panic!("missing {field}: {v}"));
        [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap(), a[3].as_f64().unwrap()]
    };

    for scale in [1.0f32, 2.0] {
        let mut secret = crate::TextEdit::new("super-secret");
        secret.set_secure(true);
        let mut rt = Runtime::new(
            State { plain: crate::TextEdit::new("Hello"), empty: crate::TextEdit::new(""), secret },
            view,
            (320.0, 640.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let tree = tree_json(&rt, 0.0);
        let els = tree["elements"].as_array().unwrap();
        let node = |k: &str| els.iter().find(|e| e["key"].as_str() == Some(k)).unwrap();

        for omitted in ["plain", "wrapper", "empty-text", "empty-input", "secure-text", "secure-input"] {
            assert!(node(omitted).get("inkBounds").is_none(), "scale={scale} {omitted}: {}", node(omitted));
        }

        let (sr, si) = (read_rect(node("start"), "rect"), read_rect(node("start"), "inkBounds"));
        assert!(si[2] > 0.0 && si[2] < 100.0 && si[3] > 0.0 && si[3] <= 24.0, "scale={scale} start={si:?}");
        assert!((si[0] - sr[0]).abs() <= 1.0 && (si[1] - sr[1]).abs() <= 1.0, "scale={scale} {sr:?} {si:?}");

        let (cr, ci) = (read_rect(node("center"), "rect"), read_rect(node("center"), "inkBounds"));
        assert!(ci[2] > 0.0 && ci[2] < 100.0, "scale={scale} center={ci:?}");
        assert!(((ci[0] + ci[2] * 0.5) - (cr[0] + cr[2] * 0.5)).abs() <= 1.5, "scale={scale} center x: {cr:?} {ci:?}");
        assert!(((ci[1] + ci[3] * 0.5) - (cr[1] + cr[3] * 0.5)).abs() <= 1.5, "scale={scale} center y: {cr:?} {ci:?}");

        let (wr, wi) = (read_rect(node("wrapped-center"), "rect"), read_rect(node("wrapped-center"), "inkBounds"));
        assert!(wi[2] > si[2] && wi[2] < wr[2], "scale={scale} wrapped-center w: {wr:?} {wi:?}");
        assert!(wi[3] > si[3] * 1.5 && wi[3] < wr[3], "scale={scale} wrapped-center h: {wr:?} {wi:?}");
        assert!(((wi[0] + wi[2] * 0.5) - (wr[0] + wr[2] * 0.5)).abs() <= 1.5, "scale={scale} wrapped-center x: {wr:?} {wi:?}");
        assert!(((wi[1] + wi[3] * 0.5) - (wr[1] + wr[3] * 0.5)).abs() <= 1.5, "scale={scale} wrapped-center y: {wr:?} {wi:?}");

        let (er, ei) = (read_rect(node("end"), "rect"), read_rect(node("end"), "inkBounds"));
        assert!(((ei[0] + ei[2]) - (er[0] + er[2])).abs() <= 1.5, "scale={scale} end x: {er:?} {ei:?}");
        assert!(((ei[1] + ei[3]) - (er[1] + er[3])).abs() <= 1.5, "scale={scale} end y: {er:?} {ei:?}");

        let (pr, pi) = (read_rect(node("padded"), "rect"), read_rect(node("padded"), "inkBounds"));
        assert!((pi[0] - (pr[0] + 36.0)).abs() <= 1.0 && (pi[1] - (pr[1] + 12.0)).abs() <= 1.0, "scale={scale} pad: {pr:?} {pi:?}");

        let (ir, ii) = (read_rect(node("input"), "rect"), read_rect(node("input"), "inkBounds"));
        assert!((ii[0] - (ir[0] + 10.0)).abs() <= 1.0, "scale={scale} input x: {ir:?} {ii:?}");
        assert!(((ii[1] + ii[3] * 0.5) - (ir[1] + ir[3] * 0.5)).abs() <= 1.5, "scale={scale} input y: {ir:?} {ii:?}");
    }
}
