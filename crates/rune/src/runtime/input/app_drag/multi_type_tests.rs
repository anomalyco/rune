use std::any::TypeId;
use std::cell::Cell;
use std::rc::Rc;

use crate::app_drag::{
    DragPayload, PayloadDragOutcome, PayloadDropSlot, PayloadHoverPhase, reset_global_for_test,
};
use crate::{Cx, El, Env, PayloadDropHandler, Runtime, col, el};

struct DragGuard;

impl DragGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for DragGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Alpha(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Beta(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Gamma(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragKind {
    Alpha(u32),
    Beta(u32),
    Gamma(u32),
}

impl DragKind {
    fn into_payload(self) -> DragPayload {
        match self {
            Self::Alpha(v) => DragPayload::new(Alpha(v)),
            Self::Beta(v) => DragPayload::new(Beta(v)),
            Self::Gamma(v) => DragPayload::new(Gamma(v)),
        }
    }
}

fn drag_and_drop<S: 'static>(
    rt: &mut Runtime<S>,
    to: (f32, f32),
    t: &mut f64,
) -> Option<String> {
    rt.pointer_down(30.0, 30.0);
    rt.pointer_move(to.0, to.1);
    *t += 1.0 / 60.0;
    rt.frame(*t);
    let hovered = rt.app_drag_hovered();
    rt.pointer_up(to.0, to.1);
    *t += 1.0 / 60.0;
    rt.frame(*t);
    hovered
}

#[test]
fn single_type_slot_has_zero_extra_allocation_and_accepts_only_registered_type() {
    let _g = DragGuard::acquire();

    struct SingleApp {
        drag: DragKind,
        hovers: Vec<PayloadHoverPhase>,
        drops: Vec<u32>,
        ends: Vec<PayloadDragOutcome>,
    }

    // Verify zero-Vec representation for single-type registration and same-type override.
    let single_el = el().on_payload_drop_as(|_: &mut SingleApp, _: &Alpha, _, _| {});
    let single_spec = single_el.handlers.app_drop.as_ref().expect("app_drop allocated");
    assert!(matches!(
        single_spec.drops,
        PayloadDropSlot::TypedOne(ty, _) if ty == TypeId::of::<Alpha>()
    ));
    assert_eq!(single_spec.extra_heap_bytes(), 0);

    let overridden_single = single_el.on_payload_drop_as(|_: &mut SingleApp, _: &Alpha, _, _| {});
    let overridden_spec = overridden_single.handlers.app_drop.as_ref().expect("app_drop allocated");
    assert!(matches!(
        overridden_spec.drops,
        PayloadDropSlot::TypedOne(ty, _) if ty == TypeId::of::<Alpha>()
    ));
    assert_eq!(overridden_spec.extra_heap_bytes(), 0);

    fn view(_: &SingleApp, _: &mut Cx<SingleApp>) -> El {
        let src = el()
            .key("src")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .drag_threshold(4.0)
            .on_drag_payload(|s: &SingleApp| Some(s.drag.into_payload()))
            .on_payload_drag_end(|s: &mut SingleApp, outcome, _| s.ends.push(outcome));
        let dst = el()
            .key("target")
            .absolute(120.0, 20.0)
            .size(180.0, 140.0)
            .on_payload_hover(|s: &mut SingleApp, h, _| s.hovers.push(h.phase()))
            .on_payload_drop_as(|s: &mut SingleApp, a: &Alpha, _, _| s.drops.push(a.0));
        col().w_full().h_full().child(src).child(dst)
    }

    let mut rt = Runtime::new(
        SingleApp { drag: DragKind::Alpha(7), hovers: Vec::new(), drops: Vec::new(), ends: Vec::new() },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut t = 0.0;
    rt.frame(t);

    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    assert_eq!(rt.state.hovers, [PayloadHoverPhase::Enter, PayloadHoverPhase::Leave]);
    assert_eq!(rt.state.drops, [7]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);

    rt.state.drag = DragKind::Beta(9);
    rt.state.hovers.clear();
    rt.state.drops.clear();
    rt.state.ends.clear();

    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t), None);
    assert!(rt.state.hovers.is_empty());
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
}

#[test]
fn chained_on_payload_drop_as_composes_types_for_hover_drop_and_bubbling() {
    let _g = DragGuard::acquire();

    struct MultiApp {
        drag: DragKind,
        allow_inner: bool,
        allow_outer: bool,
        predicate_checks: Cell<u32>,
        log: Vec<String>,
        ends: Vec<PayloadDragOutcome>,
    }

    fn view(_: &MultiApp, _: &mut Cx<MultiApp>) -> El {
        let src = el()
            .key("src")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .drag_threshold(4.0)
            .on_drag_payload(|s: &MultiApp| Some(s.drag.into_payload()))
            .on_payload_drag_end(|s: &mut MultiApp, outcome, _| s.ends.push(outcome));

        let inner = el()
            .key("inner")
            .size(120.0, 120.0)
            .accepts_payload(|s: &MultiApp, _| {
                s.predicate_checks.set(s.predicate_checks.get() + 1);
                s.allow_inner
            })
            .on_payload_hover(|s: &mut MultiApp, h, _| {
                s.log.push(format!("inner:hover:{:?}", h.phase()));
            })
            .on_payload_drop_as(|s: &mut MultiApp, a: &Alpha, pt, _| {
                s.log.push(format!("inner:alpha:{}@{:.0},{:.0}", a.0, pt.x, pt.y));
            })
            .on_payload_drop_as(|s: &mut MultiApp, b: &Beta, pt, _| {
                s.log.push(format!("inner:beta:{}@{:.0},{:.0}", b.0, pt.x, pt.y));
            });

        let outer = el()
            .key("outer")
            .absolute(120.0, 20.0)
            .size(220.0, 180.0)
            .accepts_payload(|s: &MultiApp, _| s.allow_outer)
            .on_payload_hover(|s: &mut MultiApp, h, _| {
                s.log.push(format!("outer:hover:{:?}", h.phase()));
            })
            .on_payload_drop_as(|s: &mut MultiApp, g: &Gamma, _, _| {
                s.log.push(format!("outer:gamma:{}", g.0));
            })
            .child(inner);

        col().w_full().h_full().child(src).child(outer)
    }

    let mut rt = Runtime::new(
        MultiApp {
            drag: DragKind::Alpha(10),
            allow_inner: true,
            allow_outer: true,
            predicate_checks: Cell::new(0),
            log: Vec::new(),
            ends: Vec::new(),
        },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut t = 0.0;
    rt.frame(t);

    // 1. Alpha hovers inner (Enter + Over), drops into Alpha handler before Leave.
    rt.pointer_down(30.0, 30.0);
    rt.pointer_move(160.0, 80.0);
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("inner"));
    rt.pointer_move(170.0, 85.0);
    t += 1.0 / 60.0;
    rt.frame(t);
    rt.pointer_up(170.0, 85.0);
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(
        rt.state.log,
        [
            "inner:hover:Enter",
            "inner:hover:Over",
            "inner:alpha:10@50,65",
            "inner:hover:Leave",
        ]
    );
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);

    // 2. Beta also hovers inner and dispatches exclusively to Beta handler.
    rt.state.drag = DragKind::Beta(20);
    rt.state.log.clear();
    rt.state.ends.clear();
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("inner"));
    assert_eq!(
        rt.state.log,
        ["inner:hover:Enter", "inner:beta:20@40,60", "inner:hover:Leave"]
    );
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);

    // 3. Gamma is rejected by inner without invoking inner's accepts_payload predicate,
    //    and bubbles cleanly to outer.
    rt.state.drag = DragKind::Gamma(30);
    rt.state.log.clear();
    rt.state.ends.clear();
    rt.state.predicate_checks.set(0);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("outer"));
    assert_eq!(
        rt.state.predicate_checks.get(),
        0,
        "type filter must short-circuit before accepts_payload"
    );
    assert_eq!(
        rt.state.log,
        ["outer:hover:Enter", "outer:gamma:30", "outer:hover:Leave"]
    );
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);

    // 4. When outer also rejects Gamma, no target hovers and release cancels.
    rt.state.allow_outer = false;
    rt.state.log.clear();
    rt.state.ends.clear();
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t), None);
    assert!(rt.state.log.is_empty());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);

    // 5. accepts_payload predicate still gates registered types Alpha and Beta.
    rt.state.allow_inner = false;
    rt.state.drag = DragKind::Beta(21);
    rt.state.log.clear();
    rt.state.ends.clear();
    rt.state.predicate_checks.set(0);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t), None);
    assert!(rt.state.predicate_checks.get() > 0);
    assert!(rt.state.log.is_empty());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
}

#[test]
fn same_type_override_replaces_only_matching_type_handler() {
    let _g = DragGuard::acquire();

    struct OverrideApp {
        drag: DragKind,
        drops: Vec<&'static str>,
        ends: Vec<PayloadDragOutcome>,
    }

    // Verify TypedMany updates the matching TypeId in place without duplicating entries.
    let composed = el()
        .on_payload_drop_as(|_: &mut OverrideApp, _: &Alpha, _, _| {})
        .on_payload_drop_as(|_: &mut OverrideApp, _: &Beta, _, _| {})
        .on_payload_drop_as(|_: &mut OverrideApp, _: &Alpha, _, _| {});
    let spec = composed.handlers.app_drop.as_ref().expect("app_drop allocated");
    assert!(matches!(&spec.drops, PayloadDropSlot::TypedMany(entries) if entries.len() == 2));

    fn view(_: &OverrideApp, _: &mut Cx<OverrideApp>) -> El {
        let src = el()
            .key("src")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .drag_threshold(4.0)
            .on_drag_payload(|s: &OverrideApp| Some(s.drag.into_payload()))
            .on_payload_drag_end(|s: &mut OverrideApp, outcome, _| s.ends.push(outcome));

        let dst = el()
            .key("target")
            .absolute(120.0, 20.0)
            .size(180.0, 140.0)
            .on_payload_drop_as(|s: &mut OverrideApp, _: &Alpha, _, _| s.drops.push("alpha-v1"))
            .on_payload_drop_as(|s: &mut OverrideApp, _: &Beta, _, _| s.drops.push("beta-v1"))
            .on_payload_drop_as(|s: &mut OverrideApp, _: &Alpha, _, _| s.drops.push("alpha-v2"));

        col().w_full().h_full().child(src).child(dst)
    }

    let mut rt = Runtime::new(
        OverrideApp { drag: DragKind::Alpha(1), drops: Vec::new(), ends: Vec::new() },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut t = 0.0;
    rt.frame(t);

    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Beta(2);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Gamma(3);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t), None);

    assert_eq!(rt.state.drops, ["alpha-v2", "beta-v1"]);
    assert_eq!(
        rt.state.ends,
        [
            PayloadDragOutcome::Dropped,
            PayloadDragOutcome::Dropped,
            PayloadDragOutcome::Cancelled,
        ]
    );
}

#[test]
fn interaction_between_on_payload_drop_and_on_payload_drop_as() {
    let _g = DragGuard::acquire();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        PlainUntyped,
        TypedThenUntyped,
        TypedThenErasedUntyped,
        MultiTypedThenUntyped,
        UntypedThenTyped,
    }

    struct MixApp {
        mode: Mode,
        drag: DragKind,
        drops: Vec<&'static str>,
        ends: Vec<PayloadDragOutcome>,
    }

    fn view(s: &MixApp, _: &mut Cx<MixApp>) -> El {
        let src = el()
            .key("src")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .drag_threshold(4.0)
            .on_drag_payload(|s: &MixApp| Some(s.drag.into_payload()))
            .on_payload_drag_end(|s: &mut MixApp, outcome, _| s.ends.push(outcome));

        let base = el().key("target").size(140.0, 120.0);
        let inner = match s.mode {
            Mode::PlainUntyped => base.on_payload_drop(|s: &mut MixApp, p, _, _| {
                if p.is::<Alpha>() {
                    s.drops.push("plain-alpha");
                } else if p.is::<Beta>() {
                    s.drops.push("plain-beta");
                } else if p.is::<Gamma>() {
                    s.drops.push("plain-gamma");
                }
            }),
            Mode::TypedThenUntyped => base
                .on_payload_drop_as(|s: &mut MixApp, _: &Alpha, _, _| s.drops.push("typed-alpha"))
                .on_payload_drop(|s: &mut MixApp, p, _, _| {
                    if p.is::<Alpha>() {
                        s.drops.push("untyped-alpha");
                    } else if p.is::<Beta>() {
                        s.drops.push("untyped-beta");
                    }
                }),
            Mode::TypedThenErasedUntyped => base
                .on_payload_drop_as(|s: &mut MixApp, _: &Alpha, _, _| s.drops.push("typed-alpha"))
                .on_payload_drop_handler(PayloadDropHandler::new(|s: &mut MixApp, p, _, _| {
                    if p.is::<Alpha>() {
                        s.drops.push("erased-alpha");
                    } else if p.is::<Beta>() {
                        s.drops.push("erased-beta");
                    }
                })),
            Mode::MultiTypedThenUntyped => base
                .on_payload_drop_as(|s: &mut MixApp, _: &Alpha, _, _| s.drops.push("typed-alpha"))
                .on_payload_drop_as(|s: &mut MixApp, _: &Beta, _, _| s.drops.push("typed-beta"))
                .on_payload_drop(|s: &mut MixApp, p, _, _| {
                    if p.is::<Alpha>() {
                        s.drops.push("multi-untyped-alpha");
                    } else if p.is::<Beta>() {
                        s.drops.push("multi-untyped-beta");
                    } else if p.is::<Gamma>() {
                        s.drops.push("multi-untyped-gamma");
                    }
                }),
            Mode::UntypedThenTyped => base
                .on_payload_drop(|s: &mut MixApp, _, _, _| s.drops.push("untyped"))
                .on_payload_drop_as(|s: &mut MixApp, _: &Alpha, _, _| s.drops.push("typed-alpha"))
                .on_payload_drop_as(|s: &mut MixApp, _: &Beta, _, _| s.drops.push("typed-beta")),
        };

        let outer = el()
            .key("outer")
            .absolute(120.0, 20.0)
            .size(200.0, 160.0)
            .on_payload_drop_as(|s: &mut MixApp, _: &Beta, _, _| s.drops.push("outer-beta"))
            .on_payload_drop_as(|s: &mut MixApp, _: &Gamma, _, _| s.drops.push("outer-gamma"))
            .child(inner);

        col().w_full().h_full().child(src).child(outer)
    }

    let mut rt = Runtime::new(
        MixApp {
            mode: Mode::PlainUntyped,
            drag: DragKind::Alpha(1),
            drops: Vec::new(),
            ends: Vec::new(),
        },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut t = 0.0;
    rt.frame(t);

    // 1. Plain on_payload_drop on a fresh element remains untyped and accepts every payload type.
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Beta(2);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Gamma(3);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    assert_eq!(rt.state.drops, ["plain-alpha", "plain-beta", "plain-gamma"]);

    // 2. on_payload_drop after on_payload_drop_as::<Alpha> replaces the handler while preserving
    //    the Alpha type filter, so Beta is rejected by target and bubbles to outer.
    rt.update(|s, _| {
        s.mode = Mode::TypedThenUntyped;
        s.drag = DragKind::Alpha(1);
        s.drops.clear();
        s.ends.clear();
    });
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Beta(2);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("outer"));
    assert_eq!(rt.state.drops, ["untyped-alpha", "outer-beta"]);

    // 3. on_payload_drop_handler after on_payload_drop_as::<Alpha> preserves the Alpha filter too.
    rt.update(|s, _| {
        s.mode = Mode::TypedThenErasedUntyped;
        s.drag = DragKind::Alpha(1);
        s.drops.clear();
        s.ends.clear();
    });
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Beta(2);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("outer"));
    assert_eq!(rt.state.drops, ["erased-alpha", "outer-beta"]);

    // 4. on_payload_drop after chained typed handlers preserves all registered types (Alpha, Beta)
    //    while still letting unregistered Gamma bubble to outer.
    rt.update(|s, _| {
        s.mode = Mode::MultiTypedThenUntyped;
        s.drag = DragKind::Alpha(1);
        s.drops.clear();
        s.ends.clear();
    });
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Beta(2);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Gamma(3);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("outer"));
    assert_eq!(rt.state.drops, ["multi-untyped-alpha", "multi-untyped-beta", "outer-gamma"]);

    // 5. on_payload_drop_as after on_payload_drop replaces untyped dispatch and restricts types.
    rt.update(|s, _| {
        s.mode = Mode::UntypedThenTyped;
        s.drag = DragKind::Alpha(1);
        s.drops.clear();
        s.ends.clear();
    });
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Beta(2);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Gamma(3);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("outer"));
    assert_eq!(rt.state.drops, ["typed-alpha", "typed-beta", "outer-gamma"]);
    assert_eq!(
        rt.state.ends,
        [
            PayloadDragOutcome::Dropped,
            PayloadDragOutcome::Dropped,
            PayloadDragOutcome::Dropped,
        ]
    );
}

#[test]
fn on_payload_hover_interacts_cleanly_with_chained_typed_drops_and_hover_only() {
    let _g = DragGuard::acquire();

    struct HoverApp {
        hover_only: bool,
        drag: DragKind,
        events: Vec<&'static str>,
        ends: Vec<PayloadDragOutcome>,
    }

    fn view(s: &HoverApp, _: &mut Cx<HoverApp>) -> El {
        let src = el()
            .key("src")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .drag_threshold(4.0)
            .on_drag_payload(|s: &HoverApp| Some(s.drag.into_payload()))
            .on_payload_drag_end(|s: &mut HoverApp, outcome, _| s.ends.push(outcome));

        let base = el().key("target").absolute(120.0, 20.0).size(180.0, 140.0);
        let dst = if s.hover_only {
            base.on_payload_hover(|s: &mut HoverApp, h, _| match h.phase() {
                PayloadHoverPhase::Enter => s.events.push("hover-only:enter"),
                PayloadHoverPhase::Over => s.events.push("hover-only:over"),
                PayloadHoverPhase::Leave => s.events.push("hover-only:leave"),
            })
        } else {
            // Interleave on_payload_hover between two on_payload_drop_as calls.
            base.on_payload_drop_as(|s: &mut HoverApp, _: &Alpha, _, _| s.events.push("drop:alpha"))
                .on_payload_hover(|s: &mut HoverApp, h, _| match h.phase() {
                    PayloadHoverPhase::Enter => s.events.push("hover:enter"),
                    PayloadHoverPhase::Over => s.events.push("hover:over"),
                    PayloadHoverPhase::Leave => s.events.push("hover:leave"),
                })
                .on_payload_drop_as(|s: &mut HoverApp, _: &Beta, _, _| s.events.push("drop:beta"))
        };

        col().w_full().h_full().child(src).child(dst)
    }

    let mut rt = Runtime::new(
        HoverApp {
            hover_only: false,
            drag: DragKind::Alpha(1),
            events: Vec::new(),
            ends: Vec::new(),
        },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut t = 0.0;
    rt.frame(t);

    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Beta(2);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Gamma(3);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t), None);
    assert_eq!(
        rt.state.events,
        [
            "hover:enter",
            "drop:alpha",
            "hover:leave",
            "hover:enter",
            "drop:beta",
            "hover:leave",
        ]
    );

    // Hover-only target accepts hover for any payload type, then cancels on release.
    rt.update(|s, _| {
        s.hover_only = true;
        s.drag = DragKind::Gamma(3);
        s.events.clear();
        s.ends.clear();
    });
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    assert_eq!(rt.state.events, ["hover-only:enter", "hover-only:leave"]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
}

#[test]
fn memo_reuse_detects_multi_type_drop_slot_changes() {
    let _g = DragGuard::acquire();

    // Direct slot shape & pointer equality checks across all variants.
    let f1: crate::app_drag::PayloadDropFn = Rc::new(|_, _, _, _| {});
    let f2: crate::app_drag::PayloadDropFn = Rc::new(|_, _, _, _| {});
    let none = PayloadDropSlot::None;
    let untyped1 = PayloadDropSlot::Untyped(f1.clone());
    let untyped2 = PayloadDropSlot::Untyped(f2.clone());
    let one_a1 = PayloadDropSlot::TypedOne(TypeId::of::<Alpha>(), f1.clone());
    let one_a2 = PayloadDropSlot::TypedOne(TypeId::of::<Alpha>(), f2.clone());
    let one_b = PayloadDropSlot::TypedOne(TypeId::of::<Beta>(), f1.clone());
    let many_ab1 = PayloadDropSlot::TypedMany(vec![
        (TypeId::of::<Alpha>(), f1.clone()),
        (TypeId::of::<Beta>(), f1.clone()),
    ]);
    let many_ab2 = PayloadDropSlot::TypedMany(vec![
        (TypeId::of::<Alpha>(), f1.clone()),
        (TypeId::of::<Beta>(), f2.clone()),
    ]);

    assert!(none.same_shape(&PayloadDropSlot::None));
    assert!(untyped1.same_shape(&untyped2));
    assert!(!untyped1.same_by_ptr(&untyped2));
    assert!(untyped1.same_by_ptr(&PayloadDropSlot::Untyped(f1.clone())));
    assert!(one_a1.same_shape(&one_a2));
    assert!(!one_a1.same_by_ptr(&one_a2));
    assert!(!one_a1.same_shape(&one_b));
    assert!(!one_a1.same_shape(&many_ab1));
    assert!(many_ab1.same_shape(&many_ab2));
    assert!(!many_ab1.same_by_ptr(&many_ab2));
    assert!(many_ab1.same_by_ptr(&many_ab1.clone()));

    struct MemoMultiApp {
        accept_beta: bool,
        version: u32,
        drag: DragKind,
        drops: Vec<(&'static str, u32)>,
    }

    fn view(s: &MemoMultiApp, _: &mut Cx<MemoMultiApp>) -> El {
        let v = s.version;
        let src = el()
            .key("src")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .drag_threshold(4.0)
            .on_drag_payload(|s: &MemoMultiApp| Some(s.drag.into_payload()));

        let mut dst = crate::memo::memo("memo-multi-dst", 0u32, || el().size(180.0, 140.0))
            .key("target")
            .absolute(120.0, 20.0)
            .on_payload_drop_as(move |s: &mut MemoMultiApp, a: &Alpha, _, _| {
                s.drops.push(("alpha", a.0 + v));
            });
        if s.accept_beta {
            dst = dst.on_payload_drop_as(move |s: &mut MemoMultiApp, b: &Beta, _, _| {
                s.drops.push(("beta", b.0 + v));
            });
        }

        col().w_full().h_full().child(src).child(dst)
    }

    let mut rt = Runtime::new(
        MemoMultiApp { accept_beta: false, version: 1, drag: DragKind::Beta(10), drops: Vec::new() },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut t = 0.0;
    rt.frame(t);

    // Initially only Alpha is accepted.
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t), None);

    // Enable Beta without changing the memo key; same_app_drop must detect the new typed handler.
    rt.update(|s, _| {
        s.accept_beta = true;
        s.version = 2;
    });
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    rt.state.drag = DragKind::Alpha(5);
    assert_eq!(drag_and_drop(&mut rt, (160.0, 80.0), &mut t).as_deref(), Some("target"));
    assert_eq!(rt.state.drops, [("beta", 12), ("alpha", 7)]);
}
