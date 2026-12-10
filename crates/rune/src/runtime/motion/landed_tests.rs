use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rune_motion::Intent;
use serde_json::Value;

use crate::el::motion::MotionIntent;
use crate::el::{col, el};
use crate::tooling::Trace;
use crate::{Color, Cx, El, Env, Runtime, Transition};

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

fn temp_trace(tag: &str) -> TempFile {
    TempFile(std::env::temp_dir().join(format!("rune-{tag}-{}.jsonl", std::process::id())))
}

/// Parses a JSONL trace file into `(id_by_key_suffix, frame_lines)`.
/// Keeps the latest id assigned to each element name ending in `/{key}` or equal to `{key}`.
fn parse_trace(path: &Path) -> (HashMap<String, Vec<u64>>, Vec<Value>) {
    let text = std::fs::read_to_string(path).unwrap();
    let frames: Vec<Value> = text.lines().skip(1).map(|l| serde_json::from_str(l).unwrap()).collect();
    let mut ids: HashMap<String, Vec<u64>> = HashMap::new();
    for frame in &frames {
        if let Some(metas) = frame.get("m").and_then(Value::as_array) {
            for m in metas {
                let nm = m["nm"].as_str().unwrap();
                let key = nm.rsplit('/').next().unwrap_or(nm).to_owned();
                ids.entry(key).or_default().push(m["id"].as_u64().unwrap());
            }
        }
    }
    (ids, frames)
}

fn row_for(frame: &Value, id: u64) -> Option<&Vec<Value>> {
    frame.get("e")?.as_array()?.iter().find_map(|r| {
        let arr = r.as_array()?;
        (arr[0].as_u64()? == id).then_some(arr)
    })
}

fn intent_of(frame: &Value, id: u64) -> Option<u32> {
    let flags = row_for(frame, id)?[7].as_u64()? as u32;
    Some(flags >> 8)
}

fn ai_intent_of(frame: &Value, id: u64) -> Option<u32> {
    frame.get("ai")?.as_array()?.iter().find_map(|r| {
        let arr = r.as_array()?;
        (arr[0].as_u64()? == id).then(|| arr[5].as_u64().unwrap() as u32)
    })
}

#[test]
fn instant_changes_swap_mount_unmount_and_animated_child() {
    struct State {
        swapped: bool,
        show_b: bool,
        show_c: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let row_a = el()
            .key("row-a")
            .size(100.0, 40.0)
            .fill(Color::WHITE)
            .child(el().key("label-a").size(40.0, 20.0).fill(Color::BLACK));
        let row_b = el().key("row-b").size(100.0, 40.0).fill(Color::WHITE);
        let mut list = col().key("list").size(200.0, 200.0).instant_changes();
        if s.swapped {
            if s.show_b {
                list = list.child(row_b);
            }
            list = list.child(row_a);
        } else {
            list = list.child(row_a);
            if s.show_b {
                list = list.child(row_b);
            }
        }
        if s.show_c {
            list = list.child(el().key("row-c").size(100.0, 40.0).fill(Color::WHITE));
        }
        list = list.child(
            el().key("spring")
                .animated_changes()
                .absolute(120.0, if s.swapped { 90.0 } else { 10.0 })
                .size(40.0, 20.0)
                .fill(Color::WHITE),
        );
        list
    }

    let tmp = temp_trace("landed-instant");
    let mut rt = Runtime::new(
        State { swapped: false, show_b: true, show_c: false },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame.enable_trace_channels(true);
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);
        // Frame 0: initial mount.
        rt.frame(0.0);
        trace.frame(&mut rt, 0.0, 0.0);
        // Frame 1: swap rows inside instant_changes, move animated_changes child on a spring.
        rt.update(|s, tx| {
            s.swapped = true;
            tx.animated();
        });
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 1000.0 / 60.0, 0.0);
        // Frame 2: next frame, no commit.
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 2000.0 / 60.0, 0.0);
        // Frame 3: mount row-c and remove row-b inside instant_changes.
        rt.update(|s, tx| {
            s.show_b = false;
            s.show_c = true;
            tx.animated();
        });
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 3000.0 / 60.0, 0.0);
        // Frame 4: next frame, no commit.
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 4000.0 / 60.0, 0.0);
    }

    let (ids, frames) = parse_trace(&tmp.0);
    let row_a = ids["row-a"][0];
    let label_a = ids["label-a"][0];
    let row_b = ids["row-b"][0];
    let row_c = ids["row-c"][0];
    let spring = ids["spring"][0];

    // Frame 1: swapped rows and nested child carry POSITION; animated_changes child springs with 0.
    assert_eq!(intent_of(&frames[1], row_a), Some(Intent::POSITION));
    assert_eq!(intent_of(&frames[1], row_b), Some(Intent::POSITION));
    assert_eq!(intent_of(&frames[1], label_a), Some(Intent::POSITION));
    assert_eq!(intent_of(&frames[1], spring), Some(0));
    let spring_y1 = row_for(&frames[1], spring).unwrap()[2].as_f64().unwrap();
    assert!(spring_y1 > 10.0 && spring_y1 < 90.0, "spring child should animate, got y={spring_y1}");

    // Frame 2: one-frame landing clears back to 0; spring child stays at 0.
    assert_eq!(intent_of(&frames[2], row_a), Some(0));
    assert_eq!(intent_of(&frames[2], row_b), Some(0));
    assert_eq!(intent_of(&frames[2], label_a), Some(0));
    assert_eq!(intent_of(&frames[2], spring), Some(0));

    // Frame 3: gained row-c has TRANSITION | OPACITY; lost row-b is in g and ai.
    assert_eq!(intent_of(&frames[3], row_c), Some(Intent::TRANSITION | Intent::OPACITY));
    let gone3: Vec<u64> = frames[3]["g"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert!(gone3.contains(&row_b), "row-b must unmount immediately: {gone3:?}");
    assert_eq!(ai_intent_of(&frames[3], row_b), Some(Intent::TRANSITION | Intent::OPACITY));

    // Frame 4: row-c clears back to 0 and ai is absent.
    assert_eq!(intent_of(&frames[4], row_c), Some(0));
    assert!(frames[4].get("ai").is_none(), "no ai cuts on steady frame: {}", frames[4]);
}

#[test]
fn motion_intent_step_and_cut_export_to_trace_flags_and_ai() {
    fn view(show_cut: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col()
            .key("root")
            .size(200.0, 200.0)
            .child(
                el().key("step")
                    .size(40.0, 20.0)
                    .motion_intent(MotionIntent::STEP)
                    .child(el().key("step-child").size(20.0, 10.0)),
            )
            .child(el().key("overshoot").size(40.0, 20.0).motion_intent(MotionIntent::OVERSHOOT))
            .child(el().key("plain").size(40.0, 20.0));
        if *show_cut {
            root = root.child(
                el().key("cut")
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .motion_intent(MotionIntent::CUT | MotionIntent::OVERSHOOT)
                    .transition(Transition::none()),
            );
        }
        root
    }

    let tmp = temp_trace("landed-motion-intent");
    let mut rt = Runtime::new(true, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame.enable_trace_channels(true);
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);
        rt.frame(0.0);
        trace.frame(&mut rt, 0.0, 0.0);
        rt.update(|show, tx| {
            *show = false;
            tx.animated();
        });
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 1000.0 / 60.0, 0.0);
    }

    let (ids, frames) = parse_trace(&tmp.0);
    let step = ids["step"][0];
    let step_child = ids["step-child"][0];
    let cut = ids["cut"][0];
    let overshoot = ids["overshoot"][0];
    let plain = ids["plain"][0];

    assert_eq!(intent_of(&frames[0], step), Some(Intent::POSITION | Intent::SIZE));
    assert_eq!(intent_of(&frames[0], step_child), Some(Intent::POSITION | Intent::SIZE));
    assert_eq!(intent_of(&frames[0], cut), Some(Intent::TRANSITION | Intent::OPACITY));
    assert_eq!(intent_of(&frames[0], overshoot), Some(0));
    assert_eq!(intent_of(&frames[0], plain), Some(0));

    let gone1: Vec<u64> = frames[1]["g"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert!(gone1.contains(&cut), "cut element with Transition::none unmounts immediately");
    assert_eq!(ai_intent_of(&frames[1], cut), Some(Intent::TRANSITION | Intent::OPACITY));
}

#[test]
fn unseen_offscreen_move_opacity_mount_and_remove_landings_export_intent() {
    struct State {
        moved: bool,
        show_remove: bool,
        show_mount: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .key("root")
            .size(200.0, 200.0)
            .child(
                el().key("visible")
                    .absolute(10.0, if s.moved { 80.0 } else { 20.0 })
                    .size(40.0, 40.0)
                    .fill(Color::WHITE),
            )
            .child(
                el().key("off-move")
                    .absolute(10.0, if s.moved { 500.0 } else { 400.0 })
                    .size(40.0, 40.0)
                    .fill(Color::WHITE),
            )
            .child(
                el().key("off-fade")
                    .absolute(80.0, 400.0)
                    .size(40.0, 40.0)
                    .opacity(if s.moved { 0.4 } else { 1.0 })
                    .fill(Color::WHITE),
            );
        if s.show_remove {
            root = root.child(el().key("off-remove").absolute(10.0, 450.0).size(40.0, 40.0).fill(Color::WHITE));
        }
        if s.show_mount {
            root = root.child(el().key("off-mount").absolute(10.0, 600.0).size(40.0, 40.0).fill(Color::WHITE));
        }
        root
    }

    let tmp = temp_trace("landed-unseen");
    let mut rt = Runtime::new(
        State { moved: false, show_remove: true, show_mount: false },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame.enable_trace_channels(true);
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);
        rt.frame(0.0);
        trace.frame(&mut rt, 0.0, 0.0);
        rt.update(|s, tx| {
            s.moved = true;
            s.show_remove = false;
            s.show_mount = true;
            tx.animated();
        });
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 1000.0 / 60.0, 0.0);
        rt.frame(1.0 / 60.0);
        trace.frame(&mut rt, 2000.0 / 60.0, 0.0);
    }

    let (ids, frames) = parse_trace(&tmp.0);
    let visible = ids["visible"][0];
    let off_move = ids["off-move"][0];
    let off_fade = ids["off-fade"][0];
    let off_remove = ids["off-remove"][0];
    let off_mount = ids["off-mount"][0];

    // Frame 1: off-screen move/opacity/mount/remove all report their cut intent; in-view spring stays 0.
    assert_eq!(intent_of(&frames[1], off_move), Some(Intent::POSITION));
    assert_eq!(intent_of(&frames[1], off_fade), Some(Intent::OPACITY));
    assert_eq!(intent_of(&frames[1], off_mount), Some(Intent::TRANSITION | Intent::OPACITY));
    let gone1: Vec<u64> = frames[1]["g"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert!(gone1.contains(&off_remove), "off-screen removal unmounts immediately: {gone1:?}");
    assert_eq!(ai_intent_of(&frames[1], off_remove), Some(Intent::TRANSITION | Intent::OPACITY));
    assert_eq!(intent_of(&frames[1], visible), Some(0));
    let vis_y1 = row_for(&frames[1], visible).unwrap()[2].as_f64().unwrap();
    assert!(vis_y1 > 20.0 && vis_y1 < 80.0, "in-view element must still spring, got y={vis_y1}");

    // Frame 2: one-frame unseen landings clear to 0; in-view element remains 0; ai is absent.
    assert_eq!(intent_of(&frames[2], off_move), Some(0));
    assert_eq!(intent_of(&frames[2], off_fade), Some(0));
    assert_eq!(intent_of(&frames[2], off_mount), Some(0));
    assert_eq!(intent_of(&frames[2], visible), Some(0));
    assert!(frames[2].get("ai").is_none());
}

#[test]
fn plain_in_view_motion_stays_zero_intent_and_untraced_records_nothing() {
    struct State {
        moved: bool,
        show_item: bool,
    }

    fn plain_view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .key("root")
            .size(200.0, 200.0)
            .child(
                el().key("mover")
                    .absolute(10.0, if s.moved { 100.0 } else { 20.0 })
                    .size(40.0, 40.0)
                    .fill(Color::WHITE),
            );
        if s.show_item {
            root = root.child(el().key("item").absolute(80.0, 20.0).size(40.0, 40.0).fill(Color::WHITE));
        }
        root
    }

    let tmp = temp_trace("landed-plain");
    let mut rt = Runtime::new(State { moved: false, show_item: true }, plain_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame.enable_trace_channels(true);
    {
        let mut trace = Trace::open(&tmp.0, rt.viewport, 60.0, 1.0);
        rt.frame(0.0);
        trace.frame(&mut rt, 0.0, 0.0);
        rt.update(|s, tx| {
            s.moved = true;
            s.show_item = false;
            tx.animated();
        });
        for k in 1..=30u32 {
            rt.frame(1.0 / 60.0);
            trace.frame(&mut rt, f64::from(k) * 1000.0 / 60.0, 0.0);
        }
    }

    let (_, frames) = parse_trace(&tmp.0);
    for (k, frame) in frames.iter().enumerate() {
        assert!(frame.get("ai").is_none(), "frame {k}: unexpected ai cut in plain animation: {frame}");
        if let Some(elems) = frame.get("e").and_then(Value::as_array) {
            for row in elems {
                let flags = row[7].as_u64().unwrap() as u32;
                assert_eq!(flags >> 8, 0, "frame {k}: unexpected intent bits in plain animation: {row}");
            }
        }
    }

    // Without tracing enabled, instant_changes commits record nothing into `Landed`.
    let mut untraced = Runtime::new(
        false,
        |swapped: &bool, _: &mut Cx<bool>| {
            let a = el().key("a").size(60.0, 30.0);
            let b = el().key("b").size(60.0, 30.0);
            let list = col().key("list").size(200.0, 200.0).instant_changes();
            if *swapped { list.child(b).child(a) } else { list.child(a).child(b) }
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    untraced.frame(0.0);
    untraced.update(|swapped, tx| {
        *swapped = true;
        tx.animated();
    });
    untraced.frame(1.0 / 60.0);
    assert!(untraced.motion.landed.nodes.is_empty());
    assert!(untraced.motion.landed.gone.is_empty());
}
