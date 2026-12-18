//! Regression checks for virtual-list touch pans and explicit `El::retained_layer` subtrees when
//! `rune-present/retained-layers` is disabled (stub `PresentBridge`), and control checks when
//! enabled. Run the disabled path with:
//! `cargo test -p rune --no-default-features --features retained-paint,virtual-list --test retained_layers_disabled`

use rune::present::PresentBridge;
use rune::{
    Color, Cx, El, Env, GrowthSpec, PropertyUpdate, RetainedLayerId, RetainedLayerSpec, Runtime,
    ScrollSpec, col, el,
};

fn settle<S: 'static>(rt: &mut Runtime<S>, dt: f64) {
    let mut more = rt.frame(dt);
    for _ in 0..120 {
        if !more {
            break;
        }
        more = rt.frame(1.0 / 120.0);
    }
    assert!(!more, "runtime failed to settle within 120 frames");
}

#[test]
fn virtual_list_touch_pan_preserves_draws_and_hits_without_pending_captures() {
    fn build(_: &Option<usize>, _: &mut Cx<Option<usize>>) -> El {
        col().w_full().h_full().child(
            col()
                .key("pane")
                .size(420.0, 768.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            512,
                            192.0,
                            |_: &Option<usize>, i| format!("id{i}").into(),
                            |_: &Option<usize>, i| {
                                col()
                                    .w_full()
                                    .h(192.0)
                                    .fill(if i % 2 == 0 {
                                        Color::WHITE
                                    } else {
                                        Color::BLACK
                                    })
                                    .on_press(move |pressed: &mut Option<usize>| *pressed = Some(i))
                            },
                        ),
                ),
        )
    }

    if cfg!(feature = "layer-effects") {
        assert!(PresentBridge::ENABLED);
    }

    let mut rt = Runtime::new(None::<usize>, build, (420.0, 768.0), Env::new(true, 2.0));
    settle(&mut rt, 0.0);
    assert!(!rt.instances().is_empty());
    assert!(!rt.core().hit.hits.is_empty());

    let id = rt
        .core_mut()
        .touch_scroll_start(150.0, 450.0)
        .vertical
        .expect("vertical scrollport");
    assert_eq!(
        rt.core_mut()
            .touch_scroll_pan(150.0, 450.0, false, Some(id)),
        (Some(id), false)
    );

    for i in 1..=48usize {
        let d = (i * 8) as f32;
        rt.core_mut().touch_scroll_move(id, -d);
        let _more = rt.frame(1.0 / 120.0);

        let (_, pos) = rt.scroll_offset_f64("pane").expect("pane scroll offset");
        assert_eq!(pos, f64::from(d));
        let (_, y) = rt
            .find(&format!("id{}", (i + 48) / 24))
            .expect("center row");
        assert!(0.0 <= y && y < 768.0, "step {i}: center row y={y}");
        assert!(
            !rt.instances().is_empty(),
            "step {i}: draw instances must remain populated during touch pan"
        );

        let bridge = rt.core().paint.present.as_deref();
        if !PresentBridge::ENABLED {
            assert!(
                bridge.is_none(),
                "step {i}: stub PresentBridge must not be allocated when retained-layers is off"
            );
            assert!(
                !rt.core().tree.has_retained_layer,
                "step {i}: virtual list must not auto-arm when retained-layers is off"
            );
            assert!(
                !rt.core().hit.hits.is_empty(),
                "step {i}: hit targets must stay on the base hit list when retained-layers is off"
            );
        } else if let Some(b) = bridge {
            assert!(
                b.frame_captures.is_empty(),
                "step {i}: unconsumed frame_captures={}",
                b.frame_captures.len()
            );
        }
    }

    rt.core_mut().touch_scroll_end(Some(id), 0.0);
    settle(&mut rt, 1.0 / 120.0);
    assert!(
        !rt.instances().is_empty(),
        "draw instances must remain populated after touch-up and settling"
    );
    if !PresentBridge::ENABLED {
        assert!(rt.core().paint.present.is_none());
        assert!(!rt.core().tree.has_retained_layer);
    } else if let Some(b) = rt.core().paint.present.as_deref() {
        assert!(b.frame_captures.is_empty());
    }

    // At scroll offset 384 pt, row 3 spans 192..384 pt inside the 768 pt viewport.
    rt.click("id3");
    assert_eq!(rt.state, Some(3));
}

#[test]
fn explicit_retained_layer_and_property_update_preserve_draws_and_hits() {
    fn build(_: &u32, _: &mut Cx<u32>) -> El {
        col().size(240.0, 240.0).child(
            col()
                .size(200.0, 200.0)
                .retained_layer(RetainedLayerSpec::new(RetainedLayerId(42)))
                .child(
                    el().key("btn")
                        .size(120.0, 48.0)
                        .fill(Color::WHITE)
                        .on_press(|count: &mut u32| *count += 1),
                ),
        )
    }

    let mut rt = Runtime::new(0u32, build, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt, 0.0);
    assert!(
        !rt.instances().is_empty(),
        "explicit retained layer subtree must still emit draw instances"
    );

    if !PresentBridge::ENABLED {
        assert!(rt.core().paint.present.is_none());
        assert!(!rt.core().tree.has_retained_layer);
        assert!(!rt.core().hit.hits.is_empty());
        assert!(
            rt.present_send_property(PropertyUpdate::SetOpacity {
                id: RetainedLayerId(42),
                target: 0.5,
                spring: None,
                force_isolated: None,
            })
            .is_none()
        );
        assert!(
            rt.core().paint.present.is_none(),
            "present_send_property must not allocate a stub PresentBridge"
        );
    } else if let Some(b) = rt.core().paint.present.as_deref() {
        assert!(b.frame_captures.is_empty());
    }

    rt.click("btn");
    assert_eq!(rt.state, 1);
}
