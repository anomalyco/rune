use super::{CodeLayoutOptions, CodeLayoutSnapshot, FoldMap, FoldRange, resolve_line_starts};
use crate::Kit;

fn assert_row_partition(snap: &CodeLayoutSnapshot) {
    let mut expected_vr = 0usize;
    let mut prev_y = 0.0f32;
    for line in snap.visible_lines() {
        assert!(
            line.visual_row_count >= 1,
            "line {line:?} must have at least one visual row"
        );
        assert_eq!(
            line.first_visual_row, expected_vr,
            "non-contiguous first_visual_row: {line:?}"
        );
        for sub_row in 0..line.visual_row_count {
            let row = snap.visual_rows()[expected_vr + sub_row];
            assert_eq!(row.visual_row, expected_vr + sub_row);
            assert_eq!(row.source_line, line.source_line);
            assert_eq!(row.sub_row, sub_row);
            assert!(row.y >= prev_y, "row y regressed: {row:?} < {prev_y}");
            assert!(row.height > 0.0, "row height must be positive: {row:?}");
            prev_y = row.y;
        }
        expected_vr += line.visual_row_count;
    }
    assert_eq!(expected_vr, snap.visual_row_count());
}

#[test]
fn flat_measured_rows_cover_empty_wrapped_and_folded_lines() {
    let k = Kit::neutral(true);
    let opts = CodeLayoutOptions::new(k.ty.mono);

    let empty = CodeLayoutSnapshot::build("", &[], opts);
    assert_eq!(empty.visible_line_count(), 1);
    assert_eq!(empty.visual_row_count(), 1);
    assert_row_partition(&empty);

    let blanks = CodeLayoutSnapshot::build("\n\n\n", &[], opts);
    assert_eq!(blanks.visible_line_count(), 4);
    assert_eq!(blanks.visual_row_count(), 4);
    assert_eq!(blanks.visible_line(2).unwrap().byte_start, 2);
    assert_row_partition(&blanks);

    let long_line = format!("prefix {}", "word ".repeat(32));
    let mixed = format!("first\n\n{long_line}\n\nlast\n");
    let wrap_opts = CodeLayoutOptions {
        wrap_width: Some(120.0),
        wrap_anywhere: true,
        ..opts
    };
    let wrapped = CodeLayoutSnapshot::build(&mixed, &[], wrap_opts);
    assert_eq!(wrapped.visible_line_count(), 6);
    assert_row_partition(&wrapped);
    assert_eq!(wrapped.visible_line(0).unwrap().visual_row_count, 1);
    assert_eq!(wrapped.visible_line(1).unwrap().visual_row_count, 1);
    assert!(
        wrapped.visible_line(2).unwrap().visual_row_count >= 2,
        "long line should wrap into multiple rows: {:?}",
        wrapped.visible_line(2)
    );
    assert_eq!(wrapped.visible_line(3).unwrap().visual_row_count, 1);
    assert_eq!(wrapped.visible_line(4).unwrap().visual_row_count, 1);
    assert_eq!(wrapped.visible_line(5).unwrap().visual_row_count, 1);

    let folded = CodeLayoutSnapshot::build(&mixed, &[FoldRange::collapsed(1, 3)], wrap_opts);
    let visible_sources: Vec<usize> = folded
        .visible_lines()
        .iter()
        .map(|l| l.source_line)
        .collect();
    assert_eq!(visible_sources, [0, 1, 4, 5]);
    assert_row_partition(&folded);

    let folded_tail = CodeLayoutSnapshot::build(&mixed, &[FoldRange::collapsed(3, 5)], wrap_opts);
    let tail_sources: Vec<usize> = folded_tail
        .visible_lines()
        .iter()
        .map(|l| l.source_line)
        .collect();
    assert_eq!(tail_sources, [0, 1, 2, 3]);
    assert_row_partition(&folded_tail);
    assert!(folded_tail.visible_line(2).unwrap().visual_row_count >= 2);

    let starts = resolve_line_starts(&mixed, None);
    let fold_map = FoldMap::new(starts.len(), &[FoldRange::collapsed(1, 3)]);
    let unmeasured = CodeLayoutSnapshot::build_with_folds_inner(
        &mixed, starts, fold_map, None, wrap_opts, rune::WordBreak::Normal, false, false,
    );
    assert_eq!(unmeasured.visible_line_count(), 4);
    assert_eq!(unmeasured.visual_row_count(), 4);
    assert_eq!(unmeasured.visual_rows()[0].height, unmeasured.line_height());
    assert_row_partition(&unmeasured);
}
