use rune::{Cx, El, Env, ElementInfo, Runtime, col};

use crate::{DiagramStyle, Hover, render_streaming, render_with_hover, scene};

fn keys(src: &str) -> Vec<String> {
    let s = scene(src, &DiagramStyle::neutral(true), Some((Hover::Edges, DiagramStyle::neutral(true).text))).expect("draws");
    s.pieces.iter().map(|p| p.key.clone()).chain(s.label_keys.iter().map(|k| k.0.clone())).collect()
}

fn has(keys: &[String], want: &[&str]) -> bool {
    want.iter().all(|w| keys.iter().any(|k| k == w))
}

#[test]
fn flowchart_pieces_are_keyed_by_mermaid_id_across_rebuilds() {
    let a = keys("graph TD\n  A[Start] --> B{Ok?}\n");
    assert!(has(&a, &["n:A", "n:B", "e:A>B", "n:A.t0", "n:B.t0"]), "{a:?}");
    // A line arriving adds its own pieces and keeps every key it had.
    let b = keys("graph TD\n  A[Start] --> B{Ok?}\n  B -->|yes| C[Done]\n  B --> C\n");
    assert!(a.iter().all(|k| b.contains(k)), "{a:?} → {b:?}");
    assert!(has(&b, &["n:C", "e:B>C", "e:B>C~1", "e:B>C.t0"]), "{b:?}");
    // A subgraph is a frame by its id; nodes inside it keep their ids when it arrives around them.
    let c = keys("graph TD\n  subgraph core [Core]\n    A --> B\n  end\n  B --> C\n");
    assert!(has(&c, &["g:core", "g:core.t0", "n:A", "n:B", "n:C", "e:A>B", "e:B>C"]), "{c:?}");
}

#[test]
fn sequence_and_state_pieces_keep_their_keys_as_lines_arrive() {
    let a = keys("sequenceDiagram\n  participant A\n  participant B\n  A->>B: hi\n");
    assert!(has(&a, &["n:p0", "n:p1", "n:p0.end", "g:life0", "e:m0", "e:m0.t0"]), "{a:?}");
    let b = keys("sequenceDiagram\n  participant A\n  participant B\n  A->>B: hi\n  B-->>A: hello\n  Note over A,B: done\n");
    assert!(a.iter().all(|k| b.contains(k)), "{a:?} → {b:?}");
    assert!(has(&b, &["e:m1", "n:note2"]), "{b:?}");

    let s = keys("stateDiagram-v2\n  [*] --> Idle\n  Idle --> Busy : go\n");
    assert!(has(&s, &["n:Idle", "n:Busy", "e:Idle>Busy", "e:Idle>Busy.t0"]), "{s:?}");
}

fn find(rt: &Runtime<(String, bool)>, key: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn view(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
    let paint = DiagramStyle::neutral(true);
    let render = if s.1 { render_streaming } else { render_with_hover };
    col().w_full().children(render(&s.0, &paint, Hover::Edges, paint.text))
}

const ONE: &str = "graph TD\n  A[Start] --> B[Check]\n";
const TWO: &str = "graph TD\n  A[Start] --> B[Check]\n  B --> C[Done]\n";

#[test]
fn a_finished_diagram_shows_whole_the_frame_it_mounts() {
    let mut rt = Runtime::new((String::new(), false), view, (600.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.0 = TWO.to_owned());
    rt.frame(0.0);
    // Everything but the hover groups, which stay unlit until hovered.
    let shown: Vec<ElementInfo> = rt.elements().into_iter().filter(|e| e.key.as_deref().is_none_or(|k| !k.starts_with("hover:") && k != "lit")).collect();
    assert!(find(&rt, "n:C").is_some() && find(&rt, "e:B>C").is_some());
    for e in shown.iter().filter(|e| !e.path.contains("/hover:")) {
        assert_eq!((e.opacity, e.scale), (1.0, 1.0), "{:?} fades or grows in", e.key);
    }
    // A rebuild that adds a node shows it whole too, and moves nothing that was there.
    let mut rt = Runtime::new((ONE.to_owned(), false), view, (600.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.0 = TWO.to_owned());
    rt.frame(0.0);
    assert_eq!(find(&rt, "n:C").unwrap().opacity, 1.0);
}

#[test]
fn closing_and_reopening_a_zoomed_card_paints_one_backing_per_label() {
    const SRC: &str = "graph LR
  A[Start] --> B{Ready?}
  B -->|yes| C[Ship]
  B -->|no| D[Fix]
  D --> B
";
    fn draw(open: &bool, _: &mut Cx<bool>) -> El {
        let mut paint = DiagramStyle::neutral(true);
        paint.max_width = 600.0;
        let render = if *open { render_streaming } else { render_with_hover };
        col().w_full().child(render(SRC, &paint, Hover::Off, paint.text).unwrap()
            .w(600.0).origin(0.0, 0.0).scale(1.5))
    }
    let mut rt = Runtime::new(true, draw, (960.0, 800.0), Env::new(true, 1.0));
    let mut paths = Vec::new();
    for k in 0..=100 {
        if matches!(k, 1 | 6 | 11) {
            rt.update(|open, _| *open = !*open);
        }
        rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
        let elements = rt.elements();
        let chips: Vec<_> = elements.iter().filter(|e| e.key.as_deref().is_some_and(|key| key.ends_with(".chip"))).collect();
        assert_eq!(chips.len(), 2);
        for (i, chip) in chips.iter().enumerate() {
            if k == 0 { paths.push(chip.path.clone()); }
            assert_eq!(chip.path, paths[i]);
            assert!(!chip.exiting && chip.opacity == 1.0);
            let key = chip.key.as_deref().unwrap().strip_suffix(".chip").unwrap();
            let label = elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
            let [x, y, w, h] = label.rect;
            // Count actual layers at an interior point, not just keyed elements.
            let p = [x + 0.37 * w, y + 0.43 * h];
            let count = rt.instances.iter().filter(|inst| {
                if inst.params[1] == rune::render::KIND_TRIANGLE {
                    let [a, b, c, d] = inst.radii;
                    return crate::canvas::contains_polygon(&[[a, b], [c, d], [inst.uv[0], inst.uv[1]]], p);
                }
                // Zoomed rounded-rect chips with sub-pixel boundary slivers route through a
                // cached tinted analytic-AA coverage mask (`KIND_IMAGE`).
                if inst.params[1] == rune::render::KIND_IMAGE
                    && (inst.params[2] as u32 & rune::render::shader_consts::IMAGE_FLAG_TINT) != 0
                {
                    let [rx, ry, rw, rh] = inst.rect;
                    return p[0] >= rx && p[0] <= rx + rw && p[1] >= ry && p[1] <= ry + rh;
                }
                false
            }).count();
            assert_eq!(count, 1, "frame {k}, {key}: wanted one backing at {p:?}");
        }
    }
}

#[test]
fn a_streaming_diagram_brings_new_nodes_in_and_glides_the_rest() {
    let mut rt = Runtime::new((ONE.to_owned(), true), view, (600.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    let a = find(&rt, "n:A").unwrap();
    rt.update(|s, _| s.0 = TWO.to_owned());
    rt.frame(1.0 / 60.0);
    let c = find(&rt, "n:C").unwrap();
    assert!(c.opacity < 0.5 && c.scale < 1.0, "a new node fades and grows in: {} {}", c.opacity, c.scale);
    assert_eq!(find(&rt, "n:A").unwrap().opacity, 1.0, "what's there stays");
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    let (c, a2) = (find(&rt, "n:C").unwrap(), find(&rt, "n:A").unwrap());
    assert_eq!((c.opacity, c.scale), (1.0, 1.0));
    assert_eq!(a.path, a2.path, "the same element throughout");
}

#[test]
fn a_streaming_diagram_glides_inside_a_growth_row() {
    use rune::GrowthSpec;
    // A reply's row in a timeline snaps its contents' layout; the pieces still glide.
    #[allow(clippy::ptr_arg)] // The runtime's view takes its state type, which is a String here.
    fn view(s: &String, _: &mut Cx<String>) -> El {
        let paint = DiagramStyle::neutral(true);
        col().key("stack").w_full().growth(GrowthSpec::default())
            .child(col().key("row").w_full().children(render_streaming(s, &paint, Hover::Edges, paint.text)))
    }
    let find = |rt: &Runtime<String>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
    let mut rt = Runtime::new(TWO.to_owned(), view, (600.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let before = find(&rt, "n:B").rect;
    rt.update(|s, _| s.push_str("  Z[First] --> A\n"));
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    let after = find(&rt, "n:B").rect;
    assert!((after[1] - before[1]).abs() > 10.0, "the new node moves B: {before:?} {after:?}");
    let mut rt = Runtime::new(TWO.to_owned(), view, (600.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.push_str("  Z[First] --> A\n"));
    rt.frame(1.0 / 60.0);
    let mid = find(&rt, "n:B").rect;
    assert!((mid[1] - before[1]).abs() < (after[1] - before[1]).abs() - 1.0, "B glides, never jumps: {before:?} {mid:?} {after:?}");
}

#[test]
fn wide_branch_keeps_label_and_arrow_on_the_fitted_node() {
    fn diagram(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
        let mut paint = DiagramStyle::neutral(true).min_scale(0.35);
        paint.max_width = 320.0;
        paint.line = rune::Color::srgb(0x00ff00);
        col().key("stack").w_full().growth(rune::GrowthSpec::default())
            .child(col().key("reply").w_full().streaming(true)
                .children(render_streaming(&s.0, &paint, Hover::Edges, paint.text)))
    }

    let mut rt = Runtime::new((TWO.to_owned(), true), diagram, (360.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let before = find(&rt, "n:C").unwrap().rect;
    rt.update(|s, tx| {
        tx.instant();
        s.0.push_str("  B --> D[A much wider branch of the diagram]\n  B --> E[Another branch]\n");
    });
    let mut mid = false;
    for tick in 0..100 {
        rt.frame(1.0 / 120.0);
        let [x, y, w, h] = find(&rt, "n:C").unwrap().rect;
        let label = find(&rt, "n:C.t0").unwrap();
        let [lx, ly, lw, lh] = label.rect;
        assert!((lx + lw * 0.5 - x - w * 0.5).abs() < 2.0
            && (ly + lh * 0.5 - y - h * 0.5).abs() < 2.0, "tick {tick}: label {:?}", label.rect);
        assert!((h / before[3] - label.scale).abs() < 0.025, "tick {tick}: h={h}, scale={}", label.scale);
        mid |= label.scale < 0.97 && label.scale > 0.85;
        // The green arrowhead is real painted ink. Its tip must still meet
        // the top of C even while the other two edges are drawing in.
        let gap = rt.instances.iter()
            .filter(|i| i.params[1] == rune::render::KIND_TRIANGLE && i.fill[1] > 0.9 && i.fill[0] < 0.1)
            .flat_map(|i| [[i.radii[0], i.radii[1]], [i.radii[2], i.radii[3]], [i.uv[0], i.uv[1]]])
            .filter(|[px, _]| (x..=x + w).contains(px))
            .map(|[_, py]| (py - y).abs()).fold(f32::INFINITY, f32::min);
        assert!(gap < 5.0, "tick {tick}: tip gap {gap}, node {:?}", [x, y, w, h]);
    }
    assert!(mid && find(&rt, "n:C").unwrap().rect[3] < before[3] * 0.85);
}

#[test]
fn turned_horizontal_flowchart_keeps_parallel_arrows_on_the_fitted_node() {
    const TURNED_LR: &str = "flowchart LR
  A[Start here] --> B[Middle step]
  B --> C[Target node]
  B --> C
";
    fn diagram(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
        let mut paint = DiagramStyle::neutral(true).min_scale(0.35);
        paint.max_width = 220.0;
        paint.line = rune::Color::srgb(0x00ff00);
        col().key("stack").w_full().growth(rune::GrowthSpec::default())
            .child(col().key("reply").w_full().streaming(true)
                .children(render_streaming(&s.0, &paint, Hover::Edges, paint.text)))
    }

    let mut rt = Runtime::new((TURNED_LR.to_owned(), true), diagram, (260.0, 520.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(find(&rt, "e:B>C").is_some(), "expected turned primary edge e:B>C");
    assert!(find(&rt, "e:B>C~1").is_some(), "expected turned parallel edge e:B>C~1");
    let before = find(&rt, "n:C").unwrap().rect;
    rt.update(|s, tx| {
        tx.instant();
        s.0.push_str("  B --> D[A much wider branch of the turned diagram]
  B --> E[Another wide branch]
");
    });
    let mut mid = false;
    for tick in 0..100 {
        rt.frame(1.0 / 120.0);
        let [x, y, w, h] = find(&rt, "n:C").unwrap().rect;
        let label = find(&rt, "n:C.t0").unwrap();
        mid |= label.scale < 0.97 && label.scale > 0.85;
        let tips_near_top = rt.instances.iter()
            .filter(|i| i.params[1] == rune::render::KIND_TRIANGLE && i.fill[1] > 0.9 && i.fill[0] < 0.1)
            .filter(|i| {
                let pts = [[i.radii[0], i.radii[1]], [i.radii[2], i.radii[3]], [i.uv[0], i.uv[1]]];
                pts.iter().any(|[px, py]| (x - 4.0..=x + w + 4.0).contains(px) && (py - y).abs() < 5.0)
            })
            .count();
        assert!(tips_near_top >= 2, "tick {tick}: expected both parallel turned arrowheads on n:C top ({tips_near_top}), node {:?}", [x, y, w, h]);
    }
    assert!(mid && find(&rt, "n:C").unwrap().rect[3] < before[3] * 0.85);
}

const LOOP: &str = "flowchart LR
  A[Source] -->|begin| B[Waiting]
  B -->|continue| C[Checking]
  C -->|ready| D[Complete]
  D -->|restart process| A
";

fn diagram(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
    let mut paint = DiagramStyle::neutral(true);
    paint.max_width = if s.1 { 320.0 } else { 920.0 };
    col().key("stack").w_full().growth(rune::GrowthSpec::default())
        .child(col().key("reply").w_full().streaming(true)
            .children(render_streaming(&s.0, &paint, Hover::Edges, paint.text)))
}

#[test]
fn centred_diagram_keeps_its_screen_position_when_width_retargets() {
    fn draw(width: &f32, _: &mut Cx<f32>) -> El {
        let mut paint = DiagramStyle::neutral(true);
        paint.max_width = *width;
        col().key("stack").w_full().growth(rune::GrowthSpec::default())
            .child(col().key("reply").w_full().streaming(true)
                .children(render_streaming(LOOP, &paint, Hover::Off, paint.text)))
    }
    let mount = |width| {
        let mut rt = Runtime::new(width, draw, (960.0, 900.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt
    };
    let frames = |rt: &Runtime<f32>| {
        let els = rt.elements();
        ["diagram", "fit", "n:A", "n:B", "n:C", "n:D"].map(|name| {
            let [x, y, w, h] = els.iter().find(|e| e.key.as_deref() == Some(name)).unwrap().rect;
            [x, y, x + w, y + h]
        })
    };
    // Use separately mounted resting layouts as the two screen-space
    // destinations. A diagram-relative check cannot see a jumping parent.
    for (wide, narrow, turn) in [(920.0, 320.0, true), (320.0, 180.0, false), (920.0, 180.0, true)] {
        let mut rt = mount(wide);
        let from = frames(&rt);
        let to = frames(&mount(narrow));
        assert!((to[0][0] + to[0][2] - 960.0).abs() < 0.1);
        if narrow == 180.0 { assert!(to[5][2] - to[5][0] < (from[5][2] - from[5][0]) * 0.9); }
        let mut motion = [(0.0, 0.0); 2];
        let mut small = false;
        for k in 1..=255 {
            if matches!(k, 1 | 76 | 151 | 157 | 164 | 173) {
                small = !small;
                rt.update(|s, tx| { tx.instant(); *s = if small { narrow } else { wide }; });
            }
            rt.frame(1.0 / 120.0);
            let actual = frames(&rt);
            for (axis, state) in motion.iter_mut().enumerate() {
                let duration = if !turn { 0.24 } else if small == (axis == 0) { 0.40 } else { 0.14 };
                *state = rune::Spring::new(duration, 0.0)
                    .sample(state.0, state.1, if small { 1.0 } else { 0.0 }, 1.0 / 120.0);
            }
            for (i, rect) in actual.iter().enumerate() {
                assert!(rect[0] >= 0.0 && rect[2] <= 960.0, "frame {k}: clipped {rect:?}");
                for j in 0..4 {
                    let expected = from[i][j] + (to[i][j] - from[i][j]) * motion[j % 2].0;
                    assert!((rect[j] - expected).abs() <= 0.5,
                        "{wide} → {narrow} frame {k} box {i} edge {j}: {} vs {expected}", rect[j]);
                }
            }
        }
    }
}

#[test]
fn the_rounded_card_follows_the_drawing_through_interrupted_shrinks() {
    type State = (f32, bool, bool);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut paint = DiagramStyle::neutral(true);
        paint.max_width = s.0;
        paint.line = rune::Color::srgb(0x00ff00);
        let render = if s.2 { render_with_hover } else { render_streaming };
        let card = render(LOOP, &paint, Hover::Off, paint.text).unwrap().key("card");
        col().w_full().growth(rune::GrowthSpec::default())
            .child(col().key("reply").w_full().streaming(!s.2)
                .child(if s.1 { card.scroll_x() } else { card }))
    }
    // At 570 the diagram only scales. Returning wide must spring the border
    // with the drawing even though the row already has the room.
    // Closing the stream during the first turn must keep the rising edge too.
    for (narrow, scroll, close) in [(320.0, false, false), (320.0, true, false), (570.0, false, false), (320.0, false, true)] {
        let width = if scroll { 480.0 } else { 960.0 };
        let mut rt = Runtime::new((920.0, scroll, false), view, (width, 900.0), Env::new(true, 2.0));
        for k in 0..=if close { 75 } else { 255 } {
            if matches!(k, 1 | 76 | 151 | 157 | 164 | 173) {
                rt.update(|s, tx| { tx.instant(); s.0 = if s.0 == 920.0 { narrow } else { 920.0 }; });
            } else if close && k == 4 {
                rt.update(|s, tx| { tx.instant(); s.2 = true; });
            } else if scroll && k == 120 {
                rt.update(|_, tx| tx.scroll_to_x("card", 80.0));
            }
            rt.frame(if k == 0 { 0.0 } else { 1.0 / 120.0 });
            let elements = rt.elements();
            let get = |key: &str| elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
            let diagram = get("diagram");
            if k == 75 && narrow == 570.0 { assert!(diagram.rect[2] > 500.0 && diagram.rect[2] < 550.0); }
            if scroll && k == 120 { assert!((diagram.scrolled[0] - 80.0).abs() < 0.5); }
            // On first expansion the row reveals only part of the card.
            // After that its own rounded clip must travel with the diagram.
            let bottom = |e: &ElementInfo| e.rect[1] + e.rect[3];
            let expected = (bottom(diagram) + crate::canvas::CARD_PAD).min(bottom(get("reply")));
            let border = rt.instances.iter().find(|i| i.border[3] > 0.0 && i.radii[0] > 0.0).unwrap();
            assert!((border.rect[3] / 2.0 - expected).abs() < 0.5, "frame {k}: border at {:?}", border.rect);
            if k >= 75 {
                let ink = rt.instances.iter().find(|i| i.fill[1] > 0.9 && i.fill[0] < 0.1).unwrap();
                assert!((ink.clip[3] / 2.0 - (expected - 0.5)).abs() < 0.5, "frame {k}: clip at {:?}", ink.clip);
                assert!(bottom(get("n:D")) < ink.clip[3] / 2.0, "frame {k}: clipped last node");
                let word = get("n:D.t0");
                assert!((word.visible[3] - word.rect[3]).abs() < 0.5, "frame {k}: clipped text");
            }
        }
    }
}

#[test]
fn routes_keep_their_labels_and_ports_through_both_turns() {
    let rt = Runtime::new((LOOP.to_owned(), false), diagram, (960.0, 800.0), Env::new(true, 1.0));
    let mut run = rune::motion_gate::Run::new(rt, 120.0);
    run.step();
    let before = find(&run.rt, "n:C").unwrap().rect;
    for narrow in [true, false] {
        run.act("change width", |rt| rt.update(|s, tx| {
            if narrow { tx.instant(); }
            s.1 = narrow;
        }));
        let mut gliding = false;
        for _ in 0..75 {
            run.step();
            let rect = find(&run.rt, "n:C").unwrap().rect;
            gliding |= (10.0..80.0).contains(&(rect[1] - before[1]));
            for key in ["e:A>B", "e:D>A", "e:A>B.t0", "e:D>A.t0"] {
                let element = find(&run.rt, key).unwrap();
                assert_eq!(element.opacity, 1.0, "lost {key} on turn");
            }
        }
        assert!(gliding);
        assert_eq!(find(&run.rt, "n:C").unwrap().rect[1] > before[1] + 80.0, narrow);
    }
    let issues: Vec<_> = rune::motion_gate::check(&run.rec).into_iter()
        .filter(|f| matches!(f.kind, "ink-overlap" | "remount")).collect();
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn upright_first_mount_and_rapid_appends_keep_the_existing_edge_live() {
    let mut rt = Runtime::new((LOOP.to_owned(), true), diagram, (960.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let initial = find(&rt, "n:C").unwrap().rect;
    assert!(initial[1] > find(&rt, "n:B").unwrap().rect[1]);
    for _ in 0..50 {
        rt.frame(1.0 / 120.0);
        assert_eq!(find(&rt, "e:A>B.t0").unwrap().opacity, 1.0);
    }
    for i in 0..4 {
        rt.update(|s, tx| {
            tx.instant();
            s.0.push_str(&format!("  A --> Z{i}[Another wide branch {i}]\n"));
        });
        for _ in 0..4 {
            rt.frame(1.0 / 120.0);
            assert_eq!(find(&rt, "e:A>B.t0").unwrap().opacity, 1.0);
        }
    }
    assert_ne!(find(&rt, "n:C").unwrap().rect, initial, "no progress during a burst");
}

fn green_lines(rt: &Runtime<(String, bool)>) -> impl Iterator<Item = [f32; 4]> + '_ {
    rt.instances.iter()
        .filter(|i| i.params[1] == rune::render::KIND_SEGMENT && i.fill[1] > 0.9 && i.fill[0] < 0.1)
        .map(|i| i.radii)
}

fn tagged(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
    let mut paint = DiagramStyle::neutral(true);
    paint.line = rune::Color::srgb(0x00ff00);
    paint.max_width = 920.0;
    let card = render_streaming(&s.0, &paint, Hover::Off, paint.text).unwrap();
    col().w_full().h(if s.1 { 68.0 } else { 500.0 }).clip_y()
        .child(card.absolute(0.0, 0.0).w(920.0))
}

#[test]
fn clipping_before_the_label_keeps_the_visible_part_of_the_route() {
    let src = "flowchart TD\n  A -->|begin| B\n";
    let mut rt = Runtime::new((src.into(), true), tagged, (920.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let [_, top, _, height] = find(&rt, "n:A").unwrap().rect;
    let label = find(&rt, "e:A>B.t0").unwrap().rect;
    assert!(top + height < 68.0 && label[1] > 68.0);
    assert!(green_lines(&rt).any(|[_, y, _, end]| y.min(end) < 68.0 && y.max(end) > top + height),
        "the visible line must not be culled along with its label");
}

#[test]
fn widening_a_node_does_not_squeeze_the_cut_around_its_edge_label() {
    let src = "flowchart LR\n  A -->|begin| B\n";
    let mut rt = Runtime::new((src.into(), false), tagged, (920.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let initial = find(&rt, "n:B").unwrap().rect[2];
    rt.update(|s, tx| {
        tx.instant();
        s.0.push_str("  B[Waiting for approval] --> C\n");
    });
    for tick in 0..55 {
        rt.frame(1.0 / 120.0);
        let tag = find(&rt, "e:A>B.t0").unwrap();
        let [x, _, width, _] = tag.rect;
        let mut cuts = [f32::NEG_INFINITY, f32::INFINITY];
        for [a, _, b, _] in green_lines(&rt) {
            if a.max(b) < x + width * 0.5 {
                cuts[0] = cuts[0].max(a.max(b));
            } else {
                cuts[1] = cuts[1].min(a.min(b));
            }
        }
        for (cut, expected) in cuts.into_iter().zip([x - 5.0 * tag.scale, x + width + 5.0 * tag.scale]) {
            assert!((cut - expected).abs() < 1.0, "tick {tick}: cut {cut}, expected {expected}");
        }
    }
    assert!(find(&rt, "n:B").unwrap().rect[2] > initial + 40.0);
}

#[test]
fn labelled_connector_draws_across_the_gap_only_after_the_near_run() {
    let mut rt = Runtime::new(("flowchart LR\n  A ~~~ B\n".into(), false), tagged,
        (920.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.0 = "flowchart LR\n  A -->|begin| B\n".into());
    let mut saw_partial = false;
    let mut reached_end = false;
    for tick in 0..75 {
        rt.frame(1.0 / 120.0);
        let tag = find(&rt, "e:A>B.t0").unwrap();
        let [x, _, w, _] = tag.rect;
        let mut near_end = f32::NEG_INFINITY;
        let mut far = false;
        for [a, _, b, _] in green_lines(&rt) {
            if a.min(b) > x + w {
                far = true;
            } else {
                near_end = near_end.max(a.max(b));
            }
        }
        let near_done = near_end >= x - 5.0 * tag.scale - 1.0;
        assert!(!far || near_done, "tick {tick}: the far run drew before the near one reached the label");
        saw_partial |= near_end.is_finite() && !near_done;
        reached_end |= far;
    }
    assert!(saw_partial && reached_end);
}

/// The first labelled edge changes from eleven painted line segments to two.
/// Check the submitted instances, including every frame of interrupted turns.
#[test]
fn painted_port_slides_at_120_hz() {
    fn green(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
        let mut paint = DiagramStyle::neutral(true);
        paint.max_width = if s.1 { 320.0 } else { 920.0 };
        paint.line = rune::Color::srgb(0x00ff00);
        col().key("stack").w_full().growth(rune::GrowthSpec::default())
            .child(col().key("reply").w_full().streaming(true)
                .children(render_streaming(&s.0, &paint, Hover::Off, paint.text)))
    }

    let mut rt = Runtime::new((LOOP.to_owned(), false), green, (960.0, 900.0), Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    rune::render::cpu_boot::attach_text(rt.paint_buffers_mut().atlas);
    let (mut mix, mut velocity, mut goal) = (0.0, 0.0, 0.0);
    let spring = rune::Spring::new(0.24, 0.0);
    for k in 0..=255 {
        if let Some(narrow) = match k { 1 | 151 | 164 => Some(true), 76 | 157 | 173 => Some(false), _ => None } {
            goal = if narrow { 1.0 } else { 0.0 };
            rt.update(|s, tx| { tx.instant(); s.1 = narrow; });
        } else if k == 5 || k == 161 {
            // Equivalent rerenders must not restart the in-flight spring.
            rt.update(|s, tx| { tx.instant(); s.0.push('\n'); });
        }
        let dt = if k == 0 { 0.0 } else { 1.0 / 120.0 };
        rt.frame(dt);
        assert_label_clearance(&rt, k);
        if matches!(k, 0 | 6 | 75 | 81 | 156 | 164 | 172 | 255) {
            assert_routes_behind_text(&mut rt, k);
        }
        (mix, velocity) = spring.sample(mix, velocity, goal, dt as f32);
        let mut green = rt.instances.iter().filter(|i| i.fill[1] > 0.9 && i.fill[0] < 0.1);
        let mut lines = Vec::new();
        let head = green.find(|i| {
            if i.params[1] == rune::render::KIND_SEGMENT { lines.push(i.radii); }
            i.params[1] == rune::render::KIND_TRIANGLE
        }).unwrap();
        let tip = [head.radii[0], head.radii[1]];
        let pts = [tip, [head.radii[2], head.radii[3]], [head.uv[0], head.uv[1]]];
        let rect = |key| find(&rt, key).unwrap().rect;
        let [x, y, w, h] = rect("n:B");
        let [l, t, width, height] = rect("e:A>B.t0");
        let [ex, ey, ew, eh] = rect("e:A>B");
        let shaft = *lines.last().unwrap();

        // An independent quarter perimeter: left midpoint, circular corner, top midpoint.
        let radius = crate::style::FLOWCHART_RECT_RADIUS;
        let inset = 1.5 + radius;
        let side = h * 0.5 - inset;
        let arc = radius * std::f32::consts::FRAC_PI_2;
        let travel = mix * (side + arc + w * 0.5 - inset);
        let angle = (travel - side).clamp(0.0, arc) / radius;
        let px = x + inset - radius * angle.cos() + (travel - side - arc).max(0.0);
        let py = y + h * 0.5 - travel.min(side) - radius * angle.sin();
        let error = |p: [f32; 2], a: f32, b: f32| {
            let miss = (p[0] - a).hypot(p[1] - b);
            assert!(miss <= 0.5, "frame {k}: {p:?} vs [{a}, {b}], residual {miss}");
        };
        error(tip, px, py);
        let (sin, cos) = (mix * std::f32::consts::FRAC_PI_2).sin_cos();
        error([(pts[1][0] + pts[2][0]) * 0.5, (pts[1][1] + pts[2][1]) * 0.5], px - 8.5 * cos, py - 8.5 * sin);
        error([shaft[2], shaft[3]], px - 4.9 * cos, py - 4.9 * sin);

        let along = (shaft[2] - shaft[0]) * cos + (shaft[3] - shaft[1]) * sin;
        let across = (shaft[3] - shaft[1]) * cos - (shaft[2] - shaft[0]) * sin;
        assert!(along > 0.0 && across.abs() < 0.5, "frame {k}: shaft missed its tangent");

        let mut breaks = lines.windows(2).filter(|pair| (pair[0][2] - pair[1][0]).hypot(pair[0][3] - pair[1][1]) > 0.01);
        let cut = breaks.next().expect("missing label gap");
        assert!(breaks.next().is_none(), "frame {k}: broken shaft");
        let dx = (mix - 0.5).max(0.0) * (width + 10.0);
        let dy = mix.min(0.5) * (height + 6.0);
        error([cut[0][2], cut[0][3]], l - 5.0 + dx, t + height * 0.5 - dy);
        error([cut[1][0], cut[1][1]], l + width + 5.0 - dx, t + height * 0.5 + dy);
        for [u, v] in pts.into_iter().chain(lines.iter().flat_map(|&[a,b,c,d]| [[a,b], [c,d]])) {
            assert!((ex..=ex + ew).contains(&u) && (ey..=ey + eh).contains(&v), "frame {k}: culled ink");
            assert!(u <= l || u >= l + width || v <= t || v >= t + height, "frame {k}: ink covers text");
        }
    }
}

/// An edge can cross a different edge's label even while its own cut is
/// perfect. Removing all route ink must leave the pixels under every word
/// identical, including when the offending route comes last in draw order.
fn assert_routes_behind_text(rt: &mut Runtime<(String, bool)>, frame: usize) {
    use rune::render::cpu_boot::{Scene, Target, fill_masks, paint};

    let labels = rt.elements().into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|key| key.ends_with(".t0")))
        .collect::<Vec<_>>();
    assert_eq!(labels.len(), 8);
    let buf = rt.paint_buffers_mut();
    fill_masks(buf.atlas, 1);
    let mut hidden = buf.instances.to_vec();
    for i in &mut hidden {
        if i.fill[1] > 0.9 && i.fill[0] < 0.1 {
            i.fill = [0.0; 4];
        }
    }
    let [actual, bare] = [buf.instances, &hidden[..]].map(|instances| {
        let mut pixels = vec![0; 960 * 900 * 4];
        let scene = Scene::new(instances, buf.atlas, buf.images, (960, 900), [0.0; 4]).srgb_blend(true);
        paint(&scene, &mut Target::new(&mut pixels, 960, 900), 1).unwrap();
        pixels
    });
    assert!(actual != bare, "no visible routes at frame {frame}");
    for label in labels {
        let [x, y, w, h] = label.rect;
        for row in y.ceil() as usize..(y + h).floor() as usize {
            let line = (row * 960 + x.ceil() as usize) * 4..(row * 960 + (x + w).floor() as usize) * 4;
            assert!(actual[line.clone()] == bare[line], "frame {frame}: route over {:?} at y={row}", label.key);
        }
    }
}

/// Test the space taken by the whole chip, even when the growth row clips
/// it. A route-free pixel comparison can't detect a node hiding a label.
fn assert_label_clearance(rt: &Runtime<(String, bool)>, frame: usize) {
    let elements = rt.elements();
    let bounds = |key: &str| {
        let e = elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
        let [x, y, w, h] = e.rect;
        // The chip extends four points past the slack text box horizontally
        // and two vertically. Node frames include the outline's paint inset.
        let [dx, dy] = if key.starts_with("e:") { [4.0 * e.scale, 2.0 * e.scale] } else { [0.0; 2] };
        [x - dx, y - dy, x + w + dx, y + h + dy]
    };
    let keys = ["e:A>B.t0", "e:B>C.t0", "e:C>D.t0", "e:D>A.t0", "n:A", "n:B", "n:C", "n:D"];
    let boxes = keys.map(bounds);
    for i in 0..4 {
        let [x, y, r, b] = boxes[i];
        for j in i + 1..keys.len() {
            let [u, v, s, t] = boxes[j];
            let gap = (u - r).max(x - s).max(v - b).max(y - t);
            assert!(gap >= 1.0, "frame {frame}: {} vs {}: {gap} pt", keys[i], keys[j]);
        }
    }
}

#[test]
fn arrow_size_follows_fit_not_wrapping_nodes_or_growing_labels() {
    fn render(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
        let mut paint = DiagramStyle::neutral(true).min_scale(0.35);
        paint.max_width = if s.1 { 150.0 } else { 600.0 };
        paint.line = rune::Color::srgb(0x00ff00);
        col().w_full().children(render_streaming(&s.0, &paint, Hover::Off, paint.text))
    }
    for (small, large) in [
        ("A --> B[One]", "A --> B[One<br/>Two<br/>Three]"),
        ("A -->|go| B", "A -->|confirm the reservation now| B"),
    ] {
        let src = |s: &str| format!("flowchart TD\n  {s}\n");
        let mut rt = Runtime::new((src(small), false), render, (600.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let initial = find(&rt, "n:B").unwrap().rect[3];
        let mut shrank = false;
        for tick in 1..=190 {
            if tick == 1 || tick == 15 || tick == 100 {
                rt.update(|s, tx| {
                    tx.instant();
                    s.0 = src(if tick == 100 { small } else { large });
                    s.1 = tick == 15;
                });
            }
            rt.frame(1.0 / 120.0);
            let fit = find(&rt, "n:A.t0").unwrap().scale;
            shrank |= fit < 0.95;
            let head = rt.instances.iter().find(|i| {
                i.params[1] == rune::render::KIND_TRIANGLE && i.fill[1] > 0.9 && i.fill[0] < 0.1
            }).unwrap();
            let [x, y, ax, ay] = head.radii;
            let [left, _, width, height] = find(&rt, "n:B").unwrap().rect;
            assert!((x - left - width * 0.5).abs() < 0.1, "{large} tick {tick}: port moved off centre");
            if tick == 80 && !small.contains('|') { assert!(height > initial * 1.5); }
            let length = (x - (ax + head.uv[0]) * 0.5).hypot(y - (ay + head.uv[1]) * 0.5);
            assert!((length - 8.5 * fit).abs() < 0.06, "{large} tick {tick}: length {length}, fit {fit}");
            if tick == 190 {
                assert!((length - 8.5).abs() < 0.001 && fit == 1.0);
            }
        }
        if small.contains('|') { assert!(shrank); }
    }
}

#[test]
fn chip_canvas_stays_over_the_label_as_a_scrolled_diagram_turns_wide() {
    fn scrolled(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
        let mut paint = DiagramStyle::neutral(true);
        paint.max_width = if s.1 { 320.0 } else { 920.0 };
        let card = render_streaming(&s.0, &paint, Hover::Off, paint.text).unwrap();
        col().w_full().h(320.0).clip_y()
            .child(card.absolute(0.0, -130.0).w(960.0))
    }
    let mut rt = Runtime::new((LOOP.to_owned(), true), scrolled, (960.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| { tx.instant(); s.1 = false; });
    let mut visible = 0;
    for tick in 1..=60 {
        rt.frame(1.0 / 120.0);
        let [_, y, _, h] = find(&rt, "e:D>A.t0").unwrap().rect;
        if y + h > 0.0 {
            let [_, top, _, height] = find(&rt, "e:D>A.t0.chip").unwrap().rect;
            assert!(top + height >= y + h, "tick {tick}: chip canvas ends above the label");
            visible += 1;
        }
    }
    assert!(visible > 3 && visible < 60);
}
