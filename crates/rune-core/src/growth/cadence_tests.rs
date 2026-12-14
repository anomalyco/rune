use super::*;

const EDGE: StreamEdge = StreamEdge { mask_max: 14.0, line_lag: false, shrink: 240.0, ..edge::FEATHER };

fn line(row: &mut GrowTrack, frame: usize, prose: bool) {
    let height = row.target + 22.0;
    row.observe_text(frame as f64 / 120.0, height, prose.then_some(6.0));
    row.retarget(height);
}

fn frame(row: &mut GrowTrack) {
    for _ in 0..2 {
        row.step(GROWTH, &EDGE, false);
    }
}

#[test]
fn spaced_lines_keep_the_ordinary_climb() {
    let mut ordinary = GrowTrack::settled(0.0);
    ordinary.set_kind(true, false, None);
    let mut text = ordinary;
    for k in 0..500 {
        if k % 65 == 0 {
            line(&mut ordinary, k, false);
            line(&mut text, k, true);
        }
        frame(&mut ordinary);
        frame(&mut text);
        assert_eq!(text.h, ordinary.h);
        assert_eq!(text.text_lead(), 0.0);
    }
}

#[test]
fn bursts_share_velocity_and_stop_within_the_available_space() {
    for period in [9, 14] {
        let run = |prose| {
            let mut row = GrowTrack::settled(0.0);
            row.set_kind(true, false, None);
            let mut heights = Vec::new();
            let mut previous = 0.0;
            let mut lead = 0.0_f32;
            for k in 0..480 {
                if k < 360 && k % period == 0 { line(&mut row, k, prose); }
                if k == 360 { row.set_kind(false, false, None); }
                frame(&mut row);
                let extra = row.text_lead();
                let bottom = row.h + extra;
                assert!(bottom >= previous - 0.001 && bottom <= row.target + 0.001);
                assert!(extra <= 6.0);
                lead = lead.max(extra);
                previous = bottom;
                heights.push(row.h);
            }
            if prose { assert!(lead > 2.0); }
            assert_eq!(row.h, row.target);
            assert!(!row.moving());
            heights[90..350].windows(13).map(|w| (w[12] - 2.0 * w[6] + w[0]).abs()).sum::<f32>()
        };
        let ordinary = run(false);
        let followed = run(true);
        assert!(followed < ordinary * 0.85, "{period}: {followed} vs {ordinary}");
    }
}

#[test]
fn an_idle_gap_then_a_rewrap_cannot_replay_the_burst() {
    let mut row = GrowTrack::settled(0.0);
    row.set_kind(true, false, None);
    for k in 0..240 {
        if k < 90 && k % 10 == 0 { line(&mut row, k, true); }
        frame(&mut row);
    }
    assert!(!row.moving());
    let settled = row.h;
    row.advance_rest(12.0);
    line(&mut row, 1680, true);
    frame(&mut row);
    assert!((settled..settled + 0.5).contains(&row.h));
    row.observe_text(14.1, 96.0, None);
    row.retarget(96.0);
    row.set_kind(false, false, None);
    for _ in 0..240 { frame(&mut row); }
    assert!(!row.moving());
    assert_eq!(row.h, 96.0);
    assert_eq!(row.text_lead(), 0.0);
}
#[test]
fn a_card_or_successor_does_not_take_back_visible_text() {
    for successor in [false, true] {
        let mut row = GrowTrack::settled(0.0);
        row.set_kind(true, false, None);
        for k in 0..112 {
            if k % 10 == 0 { line(&mut row, k, true); }
            frame(&mut row);
        }
        assert!(row.text_lead() > 5.0);
        let mut bottom = row.h + row.text_lead();
        let end = row.target;
        if successor {
            row.set_kind(false, false, None);
        } else {
            row.observe_text(1.0, end + 90.0, None);
            row.retarget(end + 90.0);
        }
        for _ in 0..180 {
            let next = row.h + row.text_lead();
            assert!(next >= bottom - 0.001);
            if row.h >= end { assert_eq!(row.text_lead(), 0.0); }
            row.step_by(SUBSTEP, GROWTH, &EDGE, false, successor);
            bottom = next;
        }
    }
}

#[test]
fn slow_lines_after_a_burst_do_not_keep_the_fast_feather() {
    let mut row = GrowTrack::settled(0.0);
    row.set_kind(true, false, None);
    let mut peak = 0.0_f32;
    for k in 0..420 {
        if k < 120 && k % 10 == 0 || k >= 120 && k % 48 == 0 { line(&mut row, k, true); }
        frame(&mut row);
        if k > 270 { peak = peak.max(row.text_lead()); }
    }
    assert_eq!(peak, 0.0);
}