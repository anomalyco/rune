use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_motion::{AnimLoop, AnimRate};

use crate::live::{Live, LiveShape};
use crate::shape::Op;
use crate::vector::{
    LottieAnimation, LottieControl, LottieError, LottieLimits, LottiePlayer, LottieWarningKind,
    VectorFit, VectorNode,
};

const MOVING_BOX_JSON: &str = r#"{
  "v": "5.12.2",
  "nm": "Moving Box",
  "fr": 60,
  "ip": 0,
  "op": 60,
  "w": 200,
  "h": 100,
  "markers": [
    { "cm": "intro", "tm": 0, "dr": 30 },
    { "cm": "outro", "tm": 30, "dr": 30 }
  ],
  "layers": [
    {
      "ind": 1,
      "ty": 4,
      "nm": "Box",
      "ip": 0,
      "op": 60,
      "ks": {
        "o": { "a": 0, "k": 100 },
        "r": { "a": 0, "k": 0 },
        "p": {
          "a": 1,
          "k": [
            {
              "t": 0,
              "s": [20, 50],
              "o": { "x": [0.25], "y": [0.1] },
              "i": { "x": [0.25], "y": [1.0] }
            },
            { "t": 60, "s": [180, 50] }
          ]
        },
        "a": { "a": 0, "k": [0, 0] },
        "s": { "a": 0, "k": [100, 100] }
      },
      "shapes": [
        {
          "ty": "gr",
          "nm": "RectGroup",
          "it": [
            { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 4 } },
            { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 }, "r": 1 },
            { "ty": "tr", "p": { "a": 0, "k": [0, 0] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 0, "k": 0 }, "o": { "a": 0, "k": 100 } }
          ]
        }
      ]
    }
  ]
}"#;

fn first_rect_x(shape: &crate::shape::Shape) -> Option<f32> {
    shape.ops.iter().find_map(|op| match op {
        Op::Rect { rect, .. } | Op::RectGradient { rect, .. } => Some(rect[0]),
        Op::Fill { points, .. } | Op::FillGradient { points, .. } => {
            points.iter().map(|p| p[0]).reduce(f32::min)
        }
        Op::FillCompound { contours, .. } | Op::FillCompoundGradient { contours, .. } => contours
            .iter()
            .flat_map(|c| c.iter().map(|p| p[0]))
            .reduce(f32::min),
        _ => None,
    })
}

fn max_x(shape: &crate::shape::Shape) -> Option<f32> {
    shape.ops.iter().filter_map(|op| match op {
        Op::Rect { rect, .. } | Op::RectGradient { rect, .. } => Some(rect[0] + rect[2]),
        Op::Fill { points, .. } | Op::FillGradient { points, .. } => {
            points.iter().map(|p| p[0]).reduce(f32::max)
        }
        Op::FillCompound { contours, .. } | Op::FillCompoundGradient { contours, .. } => contours
            .iter()
            .flat_map(|c| c.iter().map(|p| p[0]))
            .reduce(f32::max),
        Op::Stroke { points, .. } | Op::StrokeStyled { points, .. } => {
            points.iter().map(|p| p[0]).reduce(f32::max)
        }
        _ => None,
    }).reduce(f32::max)
}

#[test]
fn parses_moving_box_easing_metadata_and_markers() {
    let anim = LottieAnimation::from_json_str(MOVING_BOX_JSON).expect("valid lottie");
    assert_eq!(anim.name(), Some("Moving Box"));
    assert_eq!(anim.size(), [200.0, 100.0]);
    assert!((anim.frame_rate() - 60.0).abs() <= 1e-6);
    assert!((anim.duration_secs() - 1.0).abs() <= 1e-6);
    assert_eq!(anim.markers().len(), 2);
    assert!(anim.warnings().is_empty());

    let s0 = anim.sample_shape(0.0);
    let s_mid = anim.sample_shape(0.5);
    let s1 = anim.sample_shape(1.0);
    let x0 = first_rect_x(&s0).expect("rect at t=0");
    let x_mid = first_rect_x(&s_mid).expect("rect at t=0.5");
    let x1 = first_rect_x(&s1).expect("rect at t=1");
    assert!((x0 - 10.0).abs() <= 0.5, "expected x0≈10, got {x0}");
    assert!((x1 - 170.0).abs() <= 0.5, "expected x1≈170, got {x1}");
    // CSS ease (0.25, 0.1, 0.25, 1.0) accelerates early, so midpoint is well past linear 90.
    assert!(x_mid > 110.0 && x_mid < 165.0, "expected eased x_mid > 110, got {x_mid}");
}

#[test]
fn lowers_gradients_strokes_dashes_trim_paths_polystar_and_parent_chains() {
    let json = r#"{
      "v": "5.12.2",
      "fr": 30,
      "ip": 0,
      "op": 30,
      "w": 120,
      "h": 120,
      "layers": [
        {
          "ind": 1,
          "ty": 3,
          "ip": 0,
          "op": 30,
          "ks": {
            "p": { "a": 0, "k": [20, 10] },
            "a": { "a": 0, "k": [0, 0] },
            "s": { "a": 0, "k": [100, 100] },
            "r": { "a": 0, "k": 0 },
            "o": { "a": 0, "k": 0 }
          }
        },
        {
          "ind": 2,
          "parent": 1,
          "ty": 4,
          "ip": 0,
          "op": 30,
          "ks": {
            "p": { "a": 0, "k": [30, 30] },
            "a": { "a": 0, "k": [0, 0] },
            "s": { "a": 0, "k": [100, 100] },
            "r": { "a": 0, "k": 0 },
            "o": { "a": 0, "k": 100 }
          },
          "shapes": [
            {
              "ty": "gr",
              "it": [
                { "ty": "el", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [40, 40] } },
                {
                  "ty": "gf",
                  "t": 1,
                  "s": { "a": 0, "k": [-20, 0] },
                  "e": { "a": 0, "k": [20, 0] },
                  "g": { "p": 2, "k": { "a": 0, "k": [0, 1, 0, 0, 1, 0, 0, 1] } },
                  "o": { "a": 0, "k": 100 }
                },
                {
                  "ty": "st",
                  "c": { "a": 0, "k": [1, 1, 1, 1] },
                  "o": { "a": 0, "k": 100 },
                  "w": { "a": 0, "k": 4 },
                  "lc": 3,
                  "lj": 1,
                  "ml": 4,
                  "d": [
                    { "n": "d", "v": { "a": 0, "k": 6 } },
                    { "n": "g", "v": { "a": 0, "k": 4 } },
                    { "n": "o", "v": { "a": 0, "k": 2 } }
                  ]
                },
                {
                  "ty": "tm",
                  "s": { "a": 0, "k": 0 },
                  "e": {
                    "a": 1,
                    "k": [
                      { "t": 0, "s": [25] },
                      { "t": 30, "s": [100] }
                    ]
                  },
                  "o": { "a": 0, "k": 0 }
                },
                { "ty": "tr", "p": { "a": 0, "k": [0, 0] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 0, "k": 0 }, "o": { "a": 0, "k": 100 } }
              ]
            },
            {
              "ty": "gr",
              "it": [
                { "ty": "sr", "sy": 1, "pt": { "a": 0, "k": 5 }, "p": { "a": 0, "k": [0, 0] }, "r": { "a": 0, "k": 0 }, "or": { "a": 0, "k": 12 }, "ir": { "a": 0, "k": 5 } },
                { "ty": "fl", "c": { "a": 0, "k": [0, 1, 0, 1] }, "o": { "a": 0, "k": 100 } },
                { "ty": "tr", "p": { "a": 0, "k": [0, 0] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 0, "k": 0 }, "o": { "a": 0, "k": 100 } }
              ]
            }
          ]
        }
      ]
    }"#;
    let anim = LottieAnimation::from_json_str(json).expect("valid rich lottie");
    let shape0 = anim.sample_shape(0.0);
    let shape1 = anim.sample_shape(1.0);
    // Parent null has opacity=0, which must NOT hide child (AE/Lottie inherits transform only).
    assert!(
        shape0.ops.iter().any(|op| matches!(op, Op::FillCompoundGradient { .. })),
        "gradient fill emitted"
    );
    assert!(
        shape0.ops.iter().any(|op| matches!(op, Op::StrokeStyled { .. })),
        "dashed/square styled stroke emitted"
    );
    assert_ne!(shape0, shape1, "animated trim path should change geometry between t=0 and t=1");
}

#[test]
fn lowers_precomp_solid_mask_and_alpha_track_matte_clipping() {
    let json = r##"{
      "v": "5.12.2",
      "fr": 30,
      "ip": 0,
      "op": 30,
      "w": 100,
      "h": 100,
      "assets": [
        {
          "id": "comp_0",
          "layers": [
            {
              "ind": 1,
              "ty": 1,
              "sw": 100,
              "sh": 100,
              "sc": "#ff0000",
              "ip": 0,
              "op": 30,
              "ks": { "p": { "a": 0, "k": [0, 0] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 0, "k": 0 }, "o": { "a": 0, "k": 100 } }
            }
          ]
        }
      ],
      "layers": [
        {
          "ind": 10,
          "ty": 4,
          "td": 1,
          "ip": 0,
          "op": 30,
          "ks": { "p": { "a": 0, "k": [25, 50] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 0, "k": 0 }, "o": { "a": 0, "k": 100 } },
          "shapes": [
            { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [50, 100] }, "r": { "a": 0, "k": 0 } }
          ]
        },
        {
          "ind": 11,
          "ty": 0,
          "refId": "comp_0",
          "tt": 1,
          "st": 0,
          "ip": 0,
          "op": 30,
          "ks": { "p": { "a": 0, "k": [0, 0] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 0, "k": 0 }, "o": { "a": 0, "k": 100 } },
          "masksProperties": [
            {
              "mode": "a",
              "inv": false,
              "pt": {
                "a": 0,
                "k": {
                  "c": true,
                  "v": [[0, 0], [40, 0], [40, 100], [0, 100]],
                  "i": [[0, 0], [0, 0], [0, 0], [0, 0]],
                  "o": [[0, 0], [0, 0], [0, 0], [0, 0]]
                }
              }
            }
          ]
        }
      ]
    }"##;
    let anim = LottieAnimation::from_json_str(json).expect("valid matte + mask + precomp");
    let shape = anim.sample_shape(0.0);
    assert!(!shape.is_empty(), "clipped precomp solid should emit geometry");
    // Matte clips x <= 50, mask clips x <= 40, so the 100px wide solid must be clipped to x <= 40.
    let mx = max_x(&shape).expect("max_x");
    assert!(mx <= 40.5, "expected solid clipped by matte & mask to x <= 40, got {mx}");
}

#[test]
fn records_deduplicated_warnings_for_unsupported_features() {
    let json = r#"{
      "v": "5.12.2",
      "fr": 30,
      "ip": 0,
      "op": 30,
      "w": 100,
      "h": 100,
      "layers": [
        { "ind": 1, "ty": 5, "ip": 0, "op": 30 },
        { "ind": 2, "ty": 5, "ip": 0, "op": 30 },
        { "ind": 3, "ty": 2, "ip": 0, "op": 30 },
        {
          "ind": 4,
          "ty": 4,
          "bm": 1,
          "ip": 0,
          "op": 30,
          "ks": { "p": { "a": 0, "k": [0, 0], "x": "wiggle(2,10)" } },
          "shapes": [
            { "ty": "rc", "p": { "a": 0, "k": [10, 10] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
            { "ty": "fl", "c": { "a": 0, "k": [1, 1, 1, 1] }, "o": { "a": 0, "k": 100 } }
          ]
        }
      ]
    }"#;
    let anim = LottieAnimation::from_json_str(json).expect("gracefully degrades");
    let text_warn = anim
        .warnings()
        .iter()
        .find(|w| w.kind == LottieWarningKind::TextLayerSkipped)
        .expect("text warning");
    assert_eq!(text_warn.count, 2, "two text layers deduplicated into one warning");
    assert!(anim.warnings().iter().any(|w| w.kind == LottieWarningKind::ImageLayerSkipped));
    assert!(anim.warnings().iter().any(|w| w.kind == LottieWarningKind::UnsupportedBlendMode));
    assert!(anim.warnings().iter().any(|w| w.kind == LottieWarningKind::ExpressionIgnored));
    assert!(!anim.sample_shape(0.0).is_empty(), "supported shape layer still renders");
}

#[test]
fn enforces_strict_bounds_against_hostile_and_malformed_json() {
    // 1. Oversized input rejected before JSON parse.
    let tiny = LottieLimits { max_bytes: 32, ..LottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(MOVING_BOX_JSON, &tiny),
        Err(LottieError::InputTooLarge { .. })
    ));

    // 2. Hostile deep nesting rejected during streaming parse.
    let mut deep = String::new();
    for _ in 0..80 {
        deep.push('[');
    }
    for _ in 0..80 {
        deep.push(']');
    }
    let shallow = LottieLimits { max_json_depth: 16, ..LottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(&deep, &shallow),
        Err(LottieError::JsonDepthExceeded { max: 16 })
    ));

    // 3. Hostile JSON value count rejected during streaming parse.
    let low_nodes = LottieLimits { max_json_values: 8, ..LottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(MOVING_BOX_JSON, &low_nodes),
        Err(LottieError::JsonNodeLimitExceeded { max: 8 })
    ));

    // 4. Malformed JSON syntax.
    assert!(matches!(
        LottieAnimation::from_json_str("{not valid json"),
        Err(LottieError::InvalidJson(_))
    ));

    // 5. Hostile dimensions, frame rate, and frame range.
    assert!(matches!(
        LottieAnimation::from_json_str(r#"{"w": 999999, "h": 100, "fr": 60, "ip": 0, "op": 10}"#),
        Err(LottieError::DimensionOutOfBounds { .. })
    ));
    assert!(matches!(
        LottieAnimation::from_json_str(r#"{"w": 0, "h": 100, "fr": 60, "ip": 0, "op": 10}"#),
        Err(LottieError::DimensionOutOfBounds { .. })
    ));
    assert!(matches!(
        LottieAnimation::from_json_str(r#"{"w": 100, "h": 100, "fr": 0, "ip": 0, "op": 10}"#),
        Err(LottieError::InvalidFrameRate(_))
    ));
    assert!(matches!(
        LottieAnimation::from_json_str(r#"{"w": 100, "h": 100, "fr": 60, "ip": 20, "op": 10}"#),
        Err(LottieError::InvalidFrameRange { .. })
    ));

    // 6. Circular precomp reference rejected cleanly.
    let cycle_precomp = r#"{
      "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
      "assets": [
        { "id": "a", "layers": [{ "ind": 1, "ty": 0, "refId": "b", "ip": 0, "op": 30 }] },
        { "id": "b", "layers": [{ "ind": 1, "ty": 0, "refId": "a", "ip": 0, "op": 30 }] }
      ],
      "layers": [{ "ind": 1, "ty": 0, "refId": "a", "ip": 0, "op": 30 }]
    }"#;
    assert!(matches!(
        LottieAnimation::from_json_str(cycle_precomp),
        Err(LottieError::PrecompDepthExceeded { .. })
    ));

    // 7. Keyframe & vertex count caps.
    let tiny_kf = LottieLimits { max_keyframes: 1, ..LottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(MOVING_BOX_JSON, &tiny_kf),
        Err(LottieError::KeyframeLimitExceeded { max: 1 })
    ));
    let tiny_verts = LottieLimits { max_vertices: 2, ..LottieLimits::default() };
    let tri = r#"{
      "w": 50, "h": 50, "fr": 30, "ip": 0, "op": 30,
      "layers": [{
        "ind": 1, "ty": 4, "ip": 0, "op": 30,
        "shapes": [{
          "ty": "sh",
          "ks": { "a": 0, "k": { "c": true, "v": [[0,0],[10,0],[5,10]], "i": [], "o": [] } }
        }]
      }]
    }"#;
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(tri, &tiny_verts),
        Err(LottieError::VertexLimitExceeded { max: 2 })
    ));
}

#[test]
fn lottie_player_transport_loop_segments_markers_and_reduced_motion() {
    let anim = Arc::new(LottieAnimation::from_json_str(MOVING_BOX_JSON).expect("valid lottie"));
    let mut player = LottiePlayer::new(Arc::clone(&anim));

    // Finite once play advances, finishes at t=1.0, fires completed edge once, and stops waking.
    let s0 = player.step(0.0, false, true);
    assert!(s0.advancing && s0.changed && !s0.completed);
    let s_mid = player.step(0.5, false, true);
    assert!(s_mid.advancing && s_mid.changed && !s_mid.completed);
    assert!((s_mid.frame - 30.0).abs() <= 1e-3);

    let s_end = player.step(1.2, false, true);
    assert!(!s_end.advancing && s_end.completed && s_end.next_wake_at.is_none());
    assert!(player.is_completed());
    let s_after = player.step(2.0, false, true);
    assert!(!s_after.completed && !s_after.advancing && !s_after.changed);

    // Pause, stop (rewinds to frame 0), seek_frame.
    player.stop();
    assert!(!player.is_playing());
    assert!((player.current_frame() - 0.0).abs() <= 1e-6);

    player.seek_frame(45.0);
    assert!((player.current_frame() - 45.0).abs() <= 1e-3);
    let s_paused = player.step(3.0, false, true);
    assert!(!s_paused.advancing && s_paused.next_wake_at.is_none());
    assert!((s_paused.frame - 45.0).abs() <= 1e-3);

    // Named marker segment + looping + negative reverse speed.
    assert!(player.play_marker("outro"));
    assert!(!player.play_marker("nonexistent"));
    player.set_looping(true);
    let m0 = player.step(4.0, false, true);
    assert!((m0.frame - 30.0).abs() <= 1e-3);
    let m1 = player.step(4.25, false, true);
    assert!((m1.frame - 45.0).abs() <= 1e-3);
    let m_wrap = player.step(4.75, false, true);
    assert!(m_wrap.advancing && (m_wrap.frame - 45.0).abs() <= 1e-2);

    // Ping-pong & reverse speed.
    player.clear_segment();
    player.set_loop_mode(AnimLoop::PingPong);
    player.set_speed(2.0);
    let _p0 = player.step(5.0, false, true);
    let p_back = player.step(5.75, false, true);
    assert!(p_back.advancing && p_back.velocity < 0.0);

    // Reduced motion holds configured static frame with zero wakeups.
    player.set_reduced_motion_frame(12.0);
    let rm = player.step(6.0, true, true);
    assert!(!rm.advancing && rm.next_wake_at.is_none());
    assert!((rm.frame - 12.0).abs() <= 1e-3);

    // Live<f32> scrub works even under reduced motion.
    let scrub = Live::new(0.5f32);
    let sc = player.step_with_progress(&scrub, 6.5, true, true);
    assert!(!sc.advancing && (sc.frame - 30.0).abs() <= 1e-3);

    // Hidden element never wakes or changes.
    let hid = player.step(7.0, false, false);
    assert!(!hid.advancing && !hid.changed && hid.next_wake_at.is_none());
}

#[test]
fn lottie_control_completion_callback_live_rev_and_flat_hold_sleep() {
    let hold_json = r#"{
      "w": 100, "h": 100, "fr": 60, "ip": 0, "op": 120,
      "layers": [{
        "ind": 1, "ty": 4, "ip": 0, "op": 120,
        "ks": {
          "p": {
            "a": 1,
            "k": [
              { "t": 0, "s": [10, 50], "h": 1 },
              { "t": 60, "s": [90, 50] }
            ]
          }
        },
        "shapes": [
          { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [10, 10] }, "r": { "a": 0, "k": 0 } },
          { "ty": "fl", "c": { "a": 0, "k": [1, 1, 1, 1] }, "o": { "a": 0, "k": 100 } }
        ]
      }]
    }"#;
    let anim = Arc::new(LottieAnimation::from_json_str(hold_json).expect("hold lottie"));
    let ctrl = LottieControl::new(Arc::clone(&anim));
    ctrl.set_rate(AnimRate::from_fps(30.0));
    let done_count = Arc::new(AtomicUsize::new(0));
    let done_clone = Arc::clone(&done_count);
    ctrl.on_complete(move || {
        done_clone.fetch_add(1, Ordering::SeqCst);
    });

    let rev0 = ctrl.rev().get();
    let st0 = ctrl.step(0.0, false, true);
    assert!(st0.changed && ctrl.rev().get() > rev0);
    // Flat hold until t = 1.0 s -> next_wake_at sleeps right to 1.0 s!
    assert!(
        st0.next_wake_at.is_some_and(|w| (w - 1.0).abs() <= 1e-3),
        "expected flat-hold wake at 1.0s, got {:?}",
        st0.next_wake_at
    );

    let st_done = ctrl.step(2.5, false, true);
    assert!(st_done.completed && !st_done.advancing);
    assert_eq!(done_count.load(Ordering::SeqCst), 1, "on_complete fires once");

    // LiveShape sync works cleanly through LottiePlayer.
    let live = LiveShape::default();
    let mut player = LottiePlayer::new(anim);
    let step = player.step_and_sync(1.0, false, true, &live);
    assert!(step.changed);
    let mut sampled = crate::shape::Shape::new();
    let _rev = live.read_into(&mut sampled);
    assert!(!sampled.is_empty());
    let fitted = player.sample_shape_in([200.0, 100.0], VectorFit::Contain);
    assert!(!fitted.is_empty());
}

#[test]
fn rejects_nested_repeater_and_paint_geom_amplification() {
    let mut nested = String::from(
        r#"{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]},"r":{"a":0,"k":0}},{"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}"#,
    );
    for _ in 0..5 {
        nested = format!(
            r#"{{"ty":"gr","it":[{nested},{{"ty":"rp","c":{{"a":0,"k":64}},"o":{{"a":0,"k":0}},"tr":{{"p":{{"a":0,"k":[1,0]}},"s":{{"a":0,"k":[100,100]}},"r":{{"a":0,"k":0}},"so":{{"a":0,"k":100}},"eo":{{"a":0,"k":100}}}}}}]}}"#,
        );
    }
    let repeater_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[{nested}]}}]}}"#,
    );
    assert!(repeater_bomb.len() < 2048);
    assert!(matches!(
        LottieAnimation::from_json_str(&repeater_bomb),
        Err(LottieError::ShapeLimitExceeded { .. })
    ));

    let mut items = Vec::with_capacity(160);
    items.extend(std::iter::repeat_n(
        r#"{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]},"r":{"a":0,"k":0}}"#,
        80,
    ));
    items.extend(std::iter::repeat_n(
        r#"{"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}"#,
        80,
    ));
    let paint_geom_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[{}]}}]}}"#,
        items.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&paint_geom_bomb),
        Err(LottieError::ShapeLimitExceeded { .. })
    ));
}

#[test]
fn rejects_precomp_vertex_and_keyframe_amplification() {
    let verts: Vec<String> = (0..1000).map(|i| format!("[{i},0]")).collect();
    let precomp_refs: Vec<String> = (1..=200)
        .map(|ind| format!(r#"{{"ind":{ind},"ty":0,"refId":"heavy_v","st":0,"ip":0,"op":30}}"#))
        .collect();
    let vertex_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"assets":[{{"id":"heavy_v","layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[{{"ty":"sh","ks":{{"a":0,"k":{{"c":true,"v":[{}],"i":[],"o":[]}}}}}},{{"ty":"fl","c":{{"a":0,"k":[1,1,1,1]}},"o":{{"a":0,"k":100}}}}]}}]}}],"layers":[{}]}}"#,
        verts.join(","),
        precomp_refs.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&vertex_bomb),
        Err(LottieError::VertexLimitExceeded { max }) if max == LottieLimits::default().max_total_vertices
    ));

    let kfs: Vec<String> = (0..400)
        .map(|i| format!(r#"{{"t":{i},"s":[{}]}}"#, if i % 2 == 0 { 100 } else { 50 }))
        .collect();
    let kf_refs: Vec<String> = (1..=200)
        .map(|ind| format!(r#"{{"ind":{ind},"ty":0,"refId":"heavy_k","st":0,"ip":0,"op":400}}"#))
        .collect();
    let keyframe_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":400,"assets":[{{"id":"heavy_k","layers":[{{"ind":1,"ty":4,"ip":0,"op":400,"ks":{{"o":{{"a":1,"k":[{}]}}}},"shapes":[{{"ty":"rc","p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[10,10]}},"r":{{"a":0,"k":0}}}},{{"ty":"fl","c":{{"a":0,"k":[1,1,1,1]}},"o":{{"a":0,"k":100}}}}]}}]}}],"layers":[{}]}}"#,
        kfs.join(","),
        kf_refs.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&keyframe_bomb),
        Err(LottieError::KeyframeLimitExceeded { max }) if max == LottieLimits::default().max_total_keyframes
    ));
}

#[test]
fn rejects_matte_precomp_layer_amplification() {
    let mut inner_layers: Vec<String> = (1..=10)
        .map(|ind| {
            format!(
                r#"{{"ind":{ind},"ty":4,"td":1,"ip":0,"op":30,"shapes":[{{"ty":"rc","p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[20,20]}},"r":{{"a":0,"k":0}}}}]}}"#,
            )
        })
        .collect();
    inner_layers.push(
        r##"{"ind":11,"ty":1,"sw":20,"sh":20,"sc":"#ffffff","ip":0,"op":30}"##.to_owned(),
    );
    let refs: Vec<String> = (1..=5)
        .map(|ind| format!(r#"{{"ind":{ind},"ty":0,"refId":"matte_pack","st":0,"ip":0,"op":30}}"#))
        .collect();
    let matte_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"assets":[{{"id":"matte_pack","layers":[{}]}}],"layers":[{}]}}"#,
        inner_layers.join(","),
        refs.join(","),
    );
    let tight = LottieLimits { max_layers: 20, ..LottieLimits::default() };
    assert!(matches!(
        LottieAnimation::from_json_str_with_limits(&matte_bomb, &tight),
        Err(LottieError::LayerLimitExceeded { max: 20 })
    ));
}

#[test]
fn guards_extreme_frame_range_and_negative_scale_repeater() {
    assert!(matches!(
        LottieAnimation::from_json_str(
            r#"{"w": 100, "h": 100, "fr": 60, "ip": -1e308, "op": 1e308}"#
        ),
        Err(LottieError::InvalidFrameRange { .. })
    ));
    assert!(matches!(
        LottieAnimation::from_json_str(
            r#"{"w": 100, "h": 100, "fr": 60, "ip": 0, "op": 1e100}"#
        ),
        Err(LottieError::InvalidFrameRange { .. })
    ));

    let neg_scale_repeater = r#"{
      "w": 100, "h": 100, "fr": 30, "ip": 0, "op": 30,
      "layers": [{
        "ind": 1, "ty": 4, "ip": 0, "op": 30,
        "shapes": [{
          "ty": "gr",
          "it": [
            { "ty": "rc", "p": { "a": 0, "k": [20, 20] }, "s": { "a": 0, "k": [10, 10] }, "r": { "a": 0, "k": 0 } },
            { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 } },
            {
              "ty": "rp",
              "c": { "a": 0, "k": 4 },
              "o": { "a": 0, "k": 0.5 },
              "tr": {
                "p": { "a": 0, "k": [12, 0] },
                "a": { "a": 0, "k": [0, 0] },
                "s": { "a": 0, "k": [-100, -50] },
                "r": { "a": 0, "k": 0 },
                "so": { "a": 0, "k": 100 },
                "eo": { "a": 0, "k": 100 }
              }
            },
            { "ty": "tr", "p": { "a": 0, "k": [0, 0] }, "a": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [100, 100] }, "r": { "a": 0, "k": 0 }, "o": { "a": 0, "k": 100 } }
          ]
        }]
      }]
    }"#;
    let anim = LottieAnimation::from_json_str(neg_scale_repeater)
        .expect("negative-scale repeater with fractional offset parses cleanly");
    fn assert_all_transforms_finite(nodes: &[VectorNode]) {
        for node in nodes {
            match node {
                VectorNode::Group(g) => {
                    assert!(
                        g.transform.sample(0.0).to_affine().is_finite(),
                        "repeater group transform must be finite"
                    );
                    assert_all_transforms_finite(&g.children);
                }
                VectorNode::Shape(s) => {
                    assert!(
                        s.transform.sample(0.0).to_affine().is_finite(),
                        "shape transform must be finite"
                    );
                }
            }
        }
    }
    assert_all_transforms_finite(anim.scene().nodes());
    let shape = anim.sample_shape(0.0);
    assert!(!shape.is_empty(), "negative-scale repeater should still emit geometry");
    assert!(
        max_x(&shape).is_some_and(f32::is_finite),
        "emitted geometry coordinates must be finite"
    );
}

#[test]
fn rejects_per_shape_paint_copy_and_gradient_stop_amplification() {
    // 1. Many trivial geometries painted by one animated multi-stop gradient fill must be charged
    //    per copy and rejected before allocating gigabytes of deep-cloned stops.
    let stop_vals: Vec<String> = (0..32)
        .flat_map(|i| {
            let t = i as f32 / 31.0;
            [format!("{t:.3}"), "1".into(), "0".into(), "0".into()]
        })
        .collect();
    let stop_str = stop_vals.join(",");
    let grad_kfs: Vec<String> = (0..300)
        .map(|i| format!(r#"{{"t":{i},"s":[{stop_str}]}}"#))
        .collect();
    let mut items: Vec<String> = (0..200)
        .map(|_| r#"{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]},"r":{"a":0,"k":0}}"#.to_owned())
        .collect();
    items.push(format!(
        r#"{{"ty":"gf","t":1,"s":{{"a":0,"k":[0,0]}},"e":{{"a":0,"k":[10,0]}},"g":{{"p":32,"k":{{"a":1,"k":[{}]}}}},"o":{{"a":0,"k":100}}}}"#,
        grad_kfs.join(","),
    ));
    let grad_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":300,"layers":[{{"ind":1,"ty":4,"ip":0,"op":300,"shapes":[{}]}}]}}"#,
        items.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&grad_bomb),
        Err(LottieError::KeyframeLimitExceeded { .. })
    ));

    // 2. Many trivial geometries painted by one heavily animated solid fill must also charge each copy.
    let color_kfs: Vec<String> = (0..1000)
        .map(|i| format!(r#"{{"t":{i},"s":[1,0,0,1]}}"#))
        .collect();
    let mut solid_items: Vec<String> = (0..100)
        .map(|_| r#"{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]},"r":{"a":0,"k":0}}"#.to_owned())
        .collect();
    solid_items.push(format!(
        r#"{{"ty":"fl","c":{{"a":1,"k":[{}]}},"o":{{"a":0,"k":100}}}}"#,
        color_kfs.join(","),
    ));
    let solid_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":1000,"layers":[{{"ind":1,"ty":4,"ip":0,"op":1000,"shapes":[{}]}}]}}"#,
        solid_items.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&solid_bomb),
        Err(LottieError::KeyframeLimitExceeded { .. })
    ));

    // 3. Within-budget copied gradient fills are accurately reflected in estimated_bytes().
    let small_kfs: Vec<String> = (0..10)
        .map(|i| format!(r#"{{"t":{i},"s":[{stop_str}]}}"#))
        .collect();
    let mut small_items: Vec<String> = (0..20)
        .map(|_| r#"{"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]},"r":{"a":0,"k":0}}"#.to_owned())
        .collect();
    small_items.push(format!(
        r#"{{"ty":"gf","t":1,"s":{{"a":0,"k":[0,0]}},"e":{{"a":0,"k":[10,0]}},"g":{{"p":32,"k":{{"a":1,"k":[{}]}}}},"o":{{"a":0,"k":100}}}}"#,
        small_kfs.join(","),
    ));
    let small_grad = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":10,"layers":[{{"ind":1,"ty":4,"ip":0,"op":10,"shapes":[{}]}}]}}"#,
        small_items.join(","),
    );
    let anim = LottieAnimation::from_json_str(&small_grad).expect("bounded gradient copies parse");
    let min_stop_bytes = 20 * 10 * 32 * std::mem::size_of::<(f32, crate::color::Color)>();
    assert!(
        anim.estimated_bytes() >= min_stop_bytes,
        "estimated_bytes ({}) must account for copied gradient stops (>= {min_stop_bytes})",
        anim.estimated_bytes()
    );
}

#[test]
fn rejects_hidden_precomp_non_object_dag_and_matte_walk_dos() {
    // 1. Precomp packed with hidden layers referenced many times fails immediately on layer cap.
    let hidden_layers: Vec<&str> = std::iter::repeat_n(r#"{"hd":true}"#, 2_500).collect();
    let refs: Vec<String> = (1..=32)
        .map(|ind| format!(r#"{{"ind":{ind},"ty":0,"refId":"h","st":0,"ip":0,"op":30}}"#))
        .collect();
    let hidden_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"assets":[{{"id":"h","layers":[{}]}}],"layers":[{}]}}"#,
        hidden_layers.join(","),
        refs.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&hidden_bomb),
        Err(LottieError::LayerLimitExceeded { .. })
    ));

    // 2. Precomp packed with non-object layer entries also fails immediately on layer cap.
    let nulls: Vec<&str> = std::iter::repeat_n("null", 2_500).collect();
    let null_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"assets":[{{"id":"h","layers":[{}]}}],"layers":[{}]}}"#,
        nulls.join(","),
        refs.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&null_bomb),
        Err(LottieError::LayerLimitExceeded { .. })
    ));

    // 3. Exponential precomp DAG (2^14 leaf visits within max_precomp_depth = 16) fails fast.
    let mut dag_assets = Vec::new();
    for level in 0..14usize {
        let next = format!("p{}", level + 1);
        dag_assets.push(format!(
            r#"{{"id":"p{level}","layers":[{{"ind":1,"ty":0,"refId":"{next}","st":0,"ip":0,"op":30}},{{"ind":2,"ty":0,"refId":"{next}","st":0,"ip":0,"op":30}}]}}"#,
        ));
    }
    dag_assets.push(r#"{"id":"p14","layers":[{"hd":true}]}"#.to_owned());
    let dag_bomb = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"assets":[{}],"layers":[{{"ind":1,"ty":0,"refId":"p0","st":0,"ip":0,"op":30}}]}}"#,
        dag_assets.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&dag_bomb),
        Err(LottieError::LayerLimitExceeded { .. })
    ));

    // 4. Matte source with massive empty-group list exceeds the lowering walk budget immediately.
    let empty_groups: Vec<&str> = std::iter::repeat_n(r#"{"ty":"gr","it":[]}"#, 70_000).collect();
    let matte_walk_bomb = format!(
        r##"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"layers":[{{"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[{}]}},{{"ind":2,"ty":1,"sw":10,"sh":10,"sc":"#ffffff","tt":1,"tp":1,"ip":0,"op":30}}]}}"##,
        empty_groups.join(","),
    );
    assert!(matches!(
        LottieAnimation::from_json_str(&matte_walk_bomb),
        Err(LottieError::ShapeLimitExceeded { .. })
    ));

    // 5. Matte source with 200 empty groups reused by 500 matte consumers extracts ONCE via cache.
    let small_empty_groups: Vec<&str> = std::iter::repeat_n(r#"{"ty":"gr","it":[]}"#, 200).collect();
    let mut matte_layers = vec![format!(
        r#"{{"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[{}]}}"#,
        small_empty_groups.join(","),
    )];
    for ind in 2..=501 {
        matte_layers.push(format!(
            r##"{{"ind":{ind},"ty":1,"sw":10,"sh":10,"sc":"#ffffff","tt":1,"tp":1,"ip":0,"op":30}}"##
        ));
    }
    let reused_matte = format!(
        r#"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"layers":[{}]}}"#,
        matte_layers.join(","),
    );
    assert!(
        LottieAnimation::from_json_str(&reused_matte).is_ok(),
        "cached matte source extraction must handle 500 consumers without re-walking"
    );
}
