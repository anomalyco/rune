//! Regression tests verifying [`GutterPlan`] shares `Rc` fold slices across cache hits and empty
//! plans without cloning.

use std::rc::Rc;

use super::{
    GutterOptions, GutterPlan, empty_collapsed_fold_ends, empty_fold_markers, plan_cache_slot,
};
use crate::Kit;
use crate::code_editor::fold::{FoldMap, FoldRange};

fn opts(
    active_line: Option<usize>,
    wrap_width: Option<f32>,
    format_numbers: bool,
) -> GutterOptions<'static> {
    GutterOptions {
        first_line: 1,
        min_digits: None,
        explicit_width: None,
        active_line,
        wrap_width,
        wrap_pending: false,
        wrap_anywhere: false,
        word_break: rune::WordBreak::Normal,
        line_starts: None,
        format_numbers,
    }
}

#[test]
fn fold_slices_share_rc_across_cache_hits() {
    std::thread::spawn(|| {
        let style = Kit::neutral(true).ty.mono;
        let line_count = 12;
        let src = (0..line_count)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");

        let mixed_folds = FoldMap::new(
            line_count,
            &[FoldRange::expanded(1, 3), FoldRange::collapsed(5, 8)],
        );
        let mixed_disp = mixed_folds.display_text(&src, None);

        let p1 = GutterPlan::build_with_folds(
            &src,
            &mixed_disp,
            line_count,
            style,
            opts(Some(0), None, true),
            Some(&mixed_folds),
            None,
        );
        let bytes1 = plan_cache_slot().borrow().bytes();
        assert!(bytes1 > 0, "folded plan should populate GutterPlanCache");

        let p2 = GutterPlan::build_with_folds(
            &src,
            &mixed_disp,
            line_count,
            style,
            opts(Some(2), None, true),
            Some(&mixed_folds),
            None,
        );
        let p3 = GutterPlan::build_with_folds(
            &src,
            &mixed_disp,
            line_count,
            style,
            opts(Some(10), None, true),
            Some(&mixed_folds),
            None,
        );
        assert_eq!(plan_cache_slot().borrow().bytes(), bytes1);

        assert_eq!(p1.fold_markers.len(), 2);
        assert_eq!(&*p1.collapsed_fold_ends, [(5, 8)].as_slice());
        assert!(Rc::ptr_eq(&p1.fold_markers, &p2.fold_markers));
        assert!(Rc::ptr_eq(&p2.fold_markers, &p3.fold_markers));
        assert!(Rc::ptr_eq(&p1.collapsed_fold_ends, &p2.collapsed_fold_ends));
        assert!(Rc::ptr_eq(&p2.collapsed_fold_ends, &p3.collapsed_fold_ends));
        assert_eq!(p2.fold_end_for(5), 8);
        assert_eq!(p2.fold_end_for(1), 1);
        assert_eq!(p2.collapsed_header_for(7), 5);
        assert_eq!(p2.collapsed_header_for(2), 2);

        let expanded_folds = FoldMap::new(
            line_count,
            &[FoldRange::expanded(1, 3), FoldRange::expanded(5, 8)],
        );
        let exp1 = GutterPlan::build_with_folds(
            &src,
            &src,
            line_count,
            style,
            opts(Some(0), None, true),
            Some(&expanded_folds),
            None,
        );
        let exp2 = GutterPlan::build_with_folds(
            &src,
            &src,
            line_count,
            style,
            opts(Some(4), None, true),
            Some(&expanded_folds),
            None,
        );
        assert_eq!(exp1.fold_markers.len(), 2);
        assert!(exp1.collapsed_fold_ends.is_empty());
        assert!(Rc::ptr_eq(&exp1.fold_markers, &exp2.fold_markers));
        assert!(Rc::ptr_eq(
            &exp1.collapsed_fold_ends,
            &empty_collapsed_fold_ends()
        ));
        assert!(Rc::ptr_eq(
            &exp2.collapsed_fold_ends,
            &empty_collapsed_fold_ends()
        ));
    })
    .join()
    .unwrap();
}

#[test]
fn empty_fold_slices_share_singleton_rc() {
    std::thread::spawn(|| {
        let style = Kit::neutral(true).ty.mono;
        let long_line = "word ".repeat(40);
        let src = format!("{long_line}\nsecond\nthird");
        let line_count = 3;

        let default_a = GutterPlan::default();
        let default_b = GutterPlan::default();
        let uniform_1 = GutterPlan::build_with_folds(
            &src,
            &src,
            line_count,
            style,
            opts(Some(0), None, true),
            None,
            None,
        );
        let uniform_2 = GutterPlan::build_with_folds(
            &src,
            &src,
            line_count,
            style,
            opts(Some(1), None, true),
            None,
            None,
        );
        let wrapped_1 = GutterPlan::build_with_folds(
            &src,
            &src,
            line_count,
            style,
            opts(Some(0), Some(40.0), true),
            None,
            None,
        );
        let wrapped_2 = GutterPlan::build_with_folds(
            &src,
            &src,
            line_count,
            style,
            opts(Some(2), Some(40.0), true),
            None,
            None,
        );
        let no_numbers = GutterPlan::build_with_folds(
            &src,
            &src,
            line_count,
            style,
            opts(Some(0), None, false),
            None,
            None,
        );

        let empty_markers = empty_fold_markers();
        let empty_ends = empty_collapsed_fold_ends();
        for plan in [
            &default_a,
            &default_b,
            &uniform_1,
            &uniform_2,
            &wrapped_1,
            &wrapped_2,
            &no_numbers,
        ] {
            assert!(plan.fold_markers.is_empty());
            assert!(plan.collapsed_fold_ends.is_empty());
            assert!(Rc::ptr_eq(&plan.fold_markers, &empty_markers));
            assert!(Rc::ptr_eq(&plan.collapsed_fold_ends, &empty_ends));
        }
    })
    .join()
    .unwrap();
}

#[test]
fn plan_cache_promotes_hits_in_true_lru_order() {
    std::thread::spawn(|| {
        let style = Kit::neutral(true).ty.mono;
        let line_count = 12;
        let src = (0..line_count)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let folds = FoldMap::new(
            line_count,
            &[FoldRange::expanded(1, 3), FoldRange::collapsed(5, 8)],
        );
        let disp = folds.display_text(&src, None);
        let build = |first_line| {
            GutterPlan::build_with_folds(
                &src,
                &disp,
                line_count,
                style,
                GutterOptions {
                    first_line,
                    ..opts(Some(0), None, true)
                },
                Some(&folds),
                None,
            )
        };

        // Use two-digit line starts (10..=14) so all five plans have identical cached byte size.
        // Fill MAX_PLAN_CACHE_ENTRIES (4): order is [10, 11, 12, 13] (LRU -> MRU).
        let p1 = build(10);
        let p2 = build(11);
        let p3 = build(12);
        let p4 = build(13);
        let full_bytes = plan_cache_slot().borrow().bytes();
        assert!(full_bytes > 0);

        // Touching LRU `10` moves it to MRU: [11, 12, 13, 10] (unlike swap, which left `13` at LRU).
        let p1_hit = build(10);
        assert!(Rc::ptr_eq(&p1.fold_markers, &p1_hit.fold_markers));

        // Inserting `14` evicts `11` and preserves `12`, `13`, `10`, and `14`.
        let p5 = build(14);
        assert!(Rc::ptr_eq(&p3.fold_markers, &build(12).fold_markers));
        assert!(Rc::ptr_eq(&p4.fold_markers, &build(13).fold_markers));
        assert!(Rc::ptr_eq(&p1.fold_markers, &build(10).fold_markers));
        assert!(Rc::ptr_eq(&p5.fold_markers, &build(14).fold_markers));

        // Keep `p2` alive so its `Rc` allocation cannot be reused when rebuilding `11`.
        let p2_miss = build(11);
        assert!(!Rc::ptr_eq(&p2.fold_markers, &p2_miss.fold_markers));
        assert_eq!(plan_cache_slot().borrow().bytes(), full_bytes);
    })
    .join()
    .unwrap();
}
