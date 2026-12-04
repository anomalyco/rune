use super::*;

#[test]
fn a_union_covers_both_rects_and_an_intersection_their_overlap() {
    let a = [10.0, 20.0, 30.0, 40.0];
    let b = [-5.0, 25.0, 20.0, 60.0];
    assert_eq!(union(a, b), [-5.0, 20.0, 30.0, 60.0]);
    assert_eq!(union(b, a), union(a, b), "order doesn't matter");
    assert_eq!(intersect(a, b), [10.0, 25.0, 20.0, 40.0]);
    assert_eq!(intersect(a, [50.0, 50.0, 60.0, 60.0]), [50.0, 50.0, 30.0, 40.0], "apart rects invert");
}

#[test]
fn an_xywh_box_folds_into_an_edge_rect() {
    assert_eq!(union_xywh([0.0, 0.0, 0.0, 0.0], [10.0, 20.0, 30.0, 40.0]), [0.0, 0.0, 40.0, 60.0]);
    assert_eq!(union_xywh([5.0, 5.0, 5.0, 5.0], [0.0, 0.0, 10.0, 10.0]), [0.0, 0.0, 10.0, 10.0]);
}

#[test]
fn insetting_moves_each_edge_in_and_pixels_union_the_same_way() {
    assert_eq!(inset_edge([0.0, 0.0, 10.0, 20.0], [1.0, 2.0, 3.0, 4.0]), [1.0, 2.0, 7.0, 16.0]);
    assert_eq!(inset_edge([0.0, 0.0, 10.0, 10.0], [0.0; 4]), [0.0, 0.0, 10.0, 10.0]);
    assert_eq!(union_u32([1, 2, 3, 4], [0, 3, 2, 9]), [0, 2, 3, 9]);
}
