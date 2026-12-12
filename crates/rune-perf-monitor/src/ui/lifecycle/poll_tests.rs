use std::time::Duration;

use crate::ui::{IdleTimer, PanelLifecycle, PerfPanelState, PerfProcessFeed};
use crate::{MemorySample, Usage};

#[test]
fn quiet_panel_defers_shared_feed_updates_until_app_window_or_rest_activity() {
    for resume in ["app", "window", "rest"] {
        let base = rune::time::now();
        let at = |ms| base + Duration::from_millis(ms);
        let sample = |ms| MemorySample {
            at: at(ms),
            usage: Usage::default(),
            heap_live_bytes: Some(ms as i64),
        };
        let mut feed = PerfProcessFeed::manual();
        let mut panel = PerfPanelState::default();
        assert!(feed.push_sample(sample(0)));
        assert!(panel.show(&mut feed, base, 0.0).changed);
        let obs = panel.observer();
        let draw = |ms, seq| {
            obs.observe_encoded_parts_for_test(
                at(ms),
                seq,
                rune::FrameOutcome::Drawn,
                Some(1.0),
                Some(1.0),
                None,
                None,
            );
        };
        draw(300, 1);
        assert!(panel.poll_with_clock(&mut feed, at(300), 0.3, true).changed);
        assert!(
            panel
                .poll_with_clock(&mut feed, at(2500), 2.5, false)
                .changed
        );
        assert!(matches!(
            panel.lifecycle(),
            PanelLifecycle::Visible {
                timer: IdleTimer::Quiet,
                ..
            }
        ));
        draw(2505, 2); // consume the settle frame's self-draw suppression
        let rev = panel.pub_rev();
        // Simulate another window advancing the shared feed. The settled panel
        // has no timer: it only sees samples when its host happens to poll.
        for sec in 3..=5 {
            assert!(feed.push_sample(sample(sec * 1000)));
            let poll = panel.poll_with_clock(&mut feed, at(sec * 1000), sec as f64, false);
            assert!(!poll.changed && poll.wake_at.is_none());
        }
        // No host polls for nine seconds. No samples should be synthesized on resume.
        assert_eq!(feed.history().samples().count(), 4);
        assert_eq!(panel.pub_rev(), rev);
        assert_eq!(panel.snapshot().unwrap().process.samples.len(), 1);

        match resume {
            "window" => draw(14001, 3),
            "rest" => panel.on_rest(at(14001), None),
            _ => {}
        }
        let poll = panel.poll_with_clock(&mut feed, at(14002), 14.002, resume == "app");
        assert!(poll.changed, "{resume} must flush pending history");
        let snap = panel.snapshot().unwrap();
        assert_eq!(snap.process.revision, feed.revision());
        assert_eq!(snap.process.samples.len(), 4);
        assert_eq!(snap.process.latest().unwrap().heap_live_bytes, Some(5000));
    }
}
