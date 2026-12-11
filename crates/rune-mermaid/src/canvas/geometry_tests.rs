use super::{bezier, contains_polygon};

#[test]
fn an_empty_polygon_contains_nothing() {
    assert!(!contains_polygon(&[], [0.0, 0.0]));
    assert!(!contains_polygon(&[[0.0, 0.0]], [0.0, 0.0]), "a single point has no area");
}

#[test]
fn polygon_membership_follows_the_even_odd_rule() {
    let square = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    assert!(contains_polygon(&square, [5.0, 5.0]));
    assert!(!contains_polygon(&square, [15.0, 5.0]));
    assert!(!contains_polygon(&square, [-1.0, 5.0]));
    let ell = [[0.0, 0.0], [6.0, 0.0], [6.0, 2.0], [2.0, 2.0], [2.0, 6.0], [0.0, 6.0]];
    assert!(contains_polygon(&ell, [1.0, 1.0]));
    assert!(!contains_polygon(&ell, [4.0, 4.0]), "the notch is outside");
}

#[test]
fn a_cubic_hits_its_ends_and_midpoint() {
    let (a, c1, c2, b) = ([0.0, 0.0], [0.0, 4.0], [10.0, 6.0], [10.0, 10.0]);
    assert_eq!(bezier(a, c1, c2, b, 0.0), a);
    assert_eq!(bezier(a, c1, c2, b, 1.0), b);
    assert_eq!(bezier(a, c1, c2, b, 0.5), [5.0, 5.0]);
}
