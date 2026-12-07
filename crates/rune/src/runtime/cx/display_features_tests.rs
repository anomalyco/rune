use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::*;
use crate::{El, Env, Runtime, col, el, row};

#[test]
fn defaults_empty_and_preserves_el_and_tx_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 192, "El size regression");
    assert!(
        std::mem::size_of::<crate::Tx>() <= 400,
        "Tx size exceeded 400 bytes: {}",
        std::mem::size_of::<crate::Tx>(),
    );

    fn view(out: &Rc<RefCell<Vec<DisplayFeature>>>, cx: &mut Cx<Rc<RefCell<Vec<DisplayFeature>>>>) -> El {
        *out.borrow_mut() = cx.display_features().to_vec();
        el().size(800.0, 600.0)
    }
    let seen: Rc<RefCell<Vec<DisplayFeature>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(seen.clone(), view, (800.0, 600.0), Env::default());
    assert!(rt.display_features().is_empty());
    rt.frame(0.0);
    assert!(seen.borrow().is_empty());
}

#[test]
fn constructors_from_edges_builders_and_predicates() {
    let flat_fold = DisplayFeature::fold(
        [420.0, 0.0, 0.0, 700.0],
        DisplayFeatureOrientation::Vertical,
        DisplayFeatureState::Flat,
    );
    assert_eq!(flat_fold.kind, DisplayFeatureKind::Fold);
    assert!(flat_fold.is_vertical());
    assert!(!flat_fold.is_horizontal());
    assert!(flat_fold.is_flat());
    assert!(!flat_fold.is_half_opened());
    assert!(!flat_fold.is_book());
    assert!(!flat_fold.is_tabletop());
    assert!(!flat_fold.is_occluding());
    assert!(!flat_fold.is_separating());
    assert_eq!(flat_fold.occlusion, DisplayFeatureOcclusion::None);
    assert_eq!(flat_fold.right(), 420.0);
    assert_eq!(flat_fold.bottom(), 700.0);

    let book_fold = DisplayFeature::from_edges(
        420.0,
        0.0,
        420.0,
        700.0,
        DisplayFeatureKind::Fold,
        DisplayFeatureState::HalfOpened,
    );
    assert!(book_fold.is_vertical());
    assert!(book_fold.is_book());
    assert!(!book_fold.is_tabletop());
    assert!(book_fold.is_separating());
    assert!(!book_fold.is_occluding());

    let tabletop_fold = DisplayFeature::from_edges(
        0.0,
        350.0,
        840.0,
        350.0,
        DisplayFeatureKind::Fold,
        DisplayFeatureState::HalfOpened,
    );
    assert!(tabletop_fold.is_horizontal());
    assert!(tabletop_fold.is_tabletop());
    assert!(!tabletop_fold.is_book());
    assert!(tabletop_fold.is_separating());
    assert!(!tabletop_fold.is_occluding());

    let hinge = DisplayFeature::hinge(
        [400.0, 0.0, 28.0, 800.0],
        DisplayFeatureOrientation::Vertical,
        DisplayFeatureState::Flat,
    );
    assert_eq!(hinge.kind, DisplayFeatureKind::Hinge);
    assert!(hinge.is_occluding());
    assert!(hinge.is_separating());
    assert_eq!(hinge.right(), 428.0);
    assert_eq!(hinge.bottom(), 800.0);

    let custom = flat_fold
        .with_occlusion(DisplayFeatureOcclusion::Full)
        .with_separating(true);
    assert!(custom.is_occluding());
    assert!(custom.is_separating());
}

#[test]
fn sanitizes_negative_neg_zero_and_non_finite_bounds() {
    let f = DisplayFeature::fold(
        [-12.0, f32::NAN, -0.0, f32::INFINITY],
        DisplayFeatureOrientation::Vertical,
        DisplayFeatureState::Flat,
    );
    assert_eq!(f.bounds, [0.0, 0.0, 0.0, 0.0]);
    for c in f.bounds {
        assert_eq!(c.to_bits(), 0.0f32.to_bits(), "canonical +0.0 expected");
    }

    let mut mutated = DisplayFeature::hinge(
        [10.0, 20.0, 30.0, 40.0],
        DisplayFeatureOrientation::Vertical,
        DisplayFeatureState::Flat,
    );
    mutated.bounds = [f32::NEG_INFINITY, -4.5, f32::NAN, 120.0];
    let clean = mutated.sanitized();
    assert_eq!(clean.bounds, [0.0, 0.0, 0.0, 120.0]);

    // Inverted edges clamp width/height to 0.0.
    let inv = DisplayFeature::from_edges(
        300.0,
        500.0,
        100.0,
        200.0,
        DisplayFeatureKind::Fold,
        DisplayFeatureState::Flat,
    );
    assert_eq!(inv.bounds, [300.0, 500.0, 0.0, 0.0]);
}

#[test]
fn set_deduplicates_invalidates_view_and_memos_and_clears() {
    struct S {
        seen: Rc<RefCell<Vec<DisplayFeature>>>,
        view_runs: Rc<Cell<usize>>,
        memo_builds: Rc<Cell<usize>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.view_runs.set(s.view_runs.get() + 1);
        *s.seen.borrow_mut() = cx.display_features().to_vec();
        let builds = s.memo_builds.clone();
        let m = crate::memo("fold-memo", 0u32, move || {
            builds.set(builds.get() + 1);
            el().size(800.0, 600.0)
        });
        col().size(800.0, 600.0).child(m)
    }

    let seen = Rc::new(RefCell::new(Vec::new()));
    let view_runs = Rc::new(Cell::new(0));
    let memo_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S { seen: seen.clone(), view_runs: view_runs.clone(), memo_builds: memo_builds.clone() },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(view_runs.get(), 1);
    assert_eq!(memo_builds.get(), 1);
    assert!(seen.borrow().is_empty());

    // Setting empty over empty is a no-op (no rebuild or memo invalidation).
    rt.set_display_features([]);
    rt.frame(1.0 / 60.0);
    assert_eq!(view_runs.get(), 1);
    assert_eq!(memo_builds.get(), 1);

    // Setting a vertical fold wakes view and invalidates memos.
    let flat = DisplayFeature::fold(
        [400.0, 0.0, 0.0, 600.0],
        DisplayFeatureOrientation::Vertical,
        DisplayFeatureState::Flat,
    );
    rt.set_display_features([flat]);
    assert_eq!(rt.display_features(), &[flat]);
    rt.frame(2.0 / 60.0);
    assert_eq!(view_runs.get(), 2);
    assert_eq!(memo_builds.get(), 2);
    assert_eq!(*seen.borrow(), vec![flat]);

    // Equivalent unsanitized bounds (-0.0 / NaN / negative mapping to 0.0) deduplicate cleanly.
    let mut dup = flat;
    dup.bounds = [400.0, -5.0, f32::NAN, 600.0];
    rt.set_display_features([dup]);
    rt.frame(3.0 / 60.0);
    assert_eq!(view_runs.get(), 2, "identical sanitized feature must not rebuild");
    assert_eq!(memo_builds.get(), 2);

    // Posture transition Flat -> HalfOpened invalidates view and memos.
    let half = DisplayFeature::fold(
        [400.0, 0.0, 0.0, 600.0],
        DisplayFeatureOrientation::Vertical,
        DisplayFeatureState::HalfOpened,
    );
    rt.set_display_features([half]);
    rt.frame(4.0 / 60.0);
    assert_eq!(view_runs.get(), 3);
    assert_eq!(memo_builds.get(), 3);
    assert_eq!(*seen.borrow(), vec![half]);

    // Bounds shift invalidates view and memos.
    let shifted = DisplayFeature::fold(
        [412.0, 0.0, 16.0, 600.0],
        DisplayFeatureOrientation::Vertical,
        DisplayFeatureState::HalfOpened,
    );
    rt.set_display_features([shifted]);
    rt.frame(5.0 / 60.0);
    assert_eq!(view_runs.get(), 4);
    assert_eq!(memo_builds.get(), 4);
    assert_eq!(*seen.borrow(), vec![shifted]);

    // Clearing back to empty invalidates once, and a second clear is a no-op.
    rt.set_display_features([]);
    assert!(rt.display_features().is_empty());
    rt.frame(6.0 / 60.0);
    assert_eq!(view_runs.get(), 5);
    assert_eq!(memo_builds.get(), 5);
    assert!(seen.borrow().is_empty());

    rt.set_display_features([]);
    rt.frame(7.0 / 60.0);
    assert_eq!(view_runs.get(), 5);
    assert_eq!(memo_builds.get(), 5);
}

#[test]
fn headless_layout_splits_at_hinge_and_switches_to_tabletop() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        let (w, h) = cx.window_size();
        if let Some(f) = cx.display_features().iter().find(|f| f.is_separating()) {
            if f.is_vertical() {
                let left_w = f.bounds[0];
                let gap = f.bounds[2];
                let right_w = (w - f.right()).max(0.0);
                return row()
                    .size(w, h)
                    .child(el().key("pane-a").size(left_w, h))
                    .child(el().key("hinge-gap").size(gap, h))
                    .child(el().key("pane-b").size(right_w, h));
            }
            let top_h = f.bounds[1];
            let gap = f.bounds[3];
            let bot_h = (h - f.bottom()).max(0.0);
            return col()
                .size(w, h)
                .child(el().key("pane-a").size(w, top_h))
                .child(el().key("hinge-gap").size(w, gap))
                .child(el().key("pane-b").size(w, bot_h));
        }
        el().key("single").size(w, h)
    }

    let mut rt = Runtime::new((), view, (840.0, 700.0), Env::default());
    rt.frame(0.0);
    assert!(rt.find("single").is_some());

    // Asymmetric hinge at x=380, width=28: left=380, right=432.
    rt.set_display_features([DisplayFeature::hinge(
        [380.0, 0.0, 28.0, 700.0],
        DisplayFeatureOrientation::Vertical,
        DisplayFeatureState::Flat,
    )]);
    rt.frame(1.0 / 60.0);
    let elems = rt.elements();
    let pane_a = elems.iter().find(|e| e.key.as_deref() == Some("pane-a")).unwrap();
    let pane_b = elems.iter().find(|e| e.key.as_deref() == Some("pane-b")).unwrap();
    assert_eq!(pane_a.rect, [0.0, 0.0, 380.0, 700.0]);
    assert_eq!(pane_b.rect, [408.0, 0.0, 432.0, 700.0]);

    // Rotate into tabletop posture (horizontal half-opened fold at y=310).
    rt.set_display_features([DisplayFeature::fold(
        [0.0, 310.0, 840.0, 0.0],
        DisplayFeatureOrientation::Horizontal,
        DisplayFeatureState::HalfOpened,
    )]);
    rt.frame(2.0 / 60.0);
    let elems = rt.elements();
    let top = elems.iter().find(|e| e.key.as_deref() == Some("pane-a")).unwrap();
    let bot = elems.iter().find(|e| e.key.as_deref() == Some("pane-b")).unwrap();
    assert_eq!(top.target, [0.0, 0.0, 840.0, 310.0]);
    assert_eq!(bot.target, [0.0, 310.0, 840.0, 390.0]);
}

#[test]
fn parse_env_parses_valid_entries_and_skips_malformed() {
    let parsed = DisplayFeature::parse_env(
        " fold , vertical , half-opened , 400 , 0 , 0 , 800 ; \
         HINGE, h, FLAT, 0, 360.5, 720, 24 ; \
         bad,vertical,flat,0,0,0,0 ; \
         fold,diagonal,flat,0,0,0,0 ; \
         fold,v,closed,0,0,0,0 ; \
         fold,v,flat,-1,0,0,800 ; \
         fold,v,flat,NaN,0,0,800 ; \
         fold,v,flat,0,0,0,inf ; \
         fold,v,flat,0,0,0 ; \
         fold,v,flat,0,0,0,800,extra ; \
         ; \
         fold,H,half_opened,0,-0.0,600,0",
    );
    assert_eq!(parsed.len(), 3);
    assert_eq!(
        parsed[0],
        DisplayFeature::fold(
            [400.0, 0.0, 0.0, 800.0],
            DisplayFeatureOrientation::Vertical,
            DisplayFeatureState::HalfOpened,
        ),
    );
    assert_eq!(
        parsed[1],
        DisplayFeature::hinge(
            [0.0, 360.5, 720.0, 24.0],
            DisplayFeatureOrientation::Horizontal,
            DisplayFeatureState::Flat,
        ),
    );
    assert_eq!(
        parsed[2],
        DisplayFeature::fold(
            [0.0, 0.0, 600.0, 0.0],
            DisplayFeatureOrientation::Horizontal,
            DisplayFeatureState::HalfOpened,
        ),
    );
    assert_eq!(parsed[2].bounds[1].to_bits(), 0.0f32.to_bits());
    assert!(DisplayFeature::parse_env("").is_empty());
    assert!(DisplayFeature::parse_env("   ;  ; ").is_empty());
}