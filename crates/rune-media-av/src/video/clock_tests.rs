use super::Player;

#[test]
fn player_set_rate_clamps_extreme_positive_values_and_ignores_invalid() {
    let p = Player::file("missing.mp4");
    p.set_rate(2.0);
    assert_eq!(p.rate(), 2.0);
    p.set_rate(1e-22);
    assert_eq!(p.rate(), 0.01);
    p.set_rate(1_000.0);
    assert_eq!(p.rate(), 64.0);
    p.set_rate(0.0);
    p.set_rate(-2.0);
    p.set_rate(f32::NAN);
    p.set_rate(f32::INFINITY);
    assert_eq!(p.rate(), 64.0);
}
