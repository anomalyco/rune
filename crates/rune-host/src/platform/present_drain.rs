//! Re-exports pure presentation-queue drain tracking from `rune-present`.

#[doc(hidden)] pub use rune_present::pacing::drain::*;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn metal_log_pacing_ring_records_without_waking_and_wraps_cleanly() {
        let log = crate::frame::present_time::metal_log::Log::untraced();
        let now = crate::time::now();
        let mut clock_calls = 0u32;

        // Empty poll does not query the clock.
        let mut seen = Vec::new();
        log.poll_pacing_with(
            |seq, at| seen.push((seq, at)),
            || {
                clock_calls += 1;
                (now, 100.0)
            },
        );
        assert!(seen.is_empty());
        assert_eq!(clock_calls, 0);

        // Push 10 completions (wrapping the 8-slot ring), including a skipped frame (`0.0`).
        // None may request a main-loop wake.
        for seq in 1..=10u64 {
            let at = if seq == 5 {
                0.0
            } else {
                100.0 + (seq as f64) * 0.001
            };
            assert!(!log.record_presented_with(seq, at, || (now, 100.0)));
        }

        log.poll_pacing_with(
            |seq, at| seen.push((seq, at)),
            || {
                clock_calls += 1;
                (now, 100.0)
            },
        );
        assert_eq!(clock_calls, 1, "non-empty drain queries media clock once");
        assert_eq!(
            seen.len(),
            8,
            "ring retains newest 8 entries without allocation"
        );
        assert_eq!(seen.first().unwrap().0, 3);
        assert_eq!(seen.last().unwrap().0, 10);
        assert_eq!(seen[2], (5, None), "presentedTime == 0.0 maps to None");
        assert_eq!(seen[7], (10, Some(now + Duration::from_millis(10))));

        // `clear_pacing` drops unconsumed entries cleanly.
        assert!(!log.record_presented_with(11, 100.011, || (now, 100.0)));
        log.clear_pacing();
        seen.clear();
        log.poll_pacing_with(
            |seq, at| seen.push((seq, at)),
            || {
                clock_calls += 1;
                (now, 100.0)
            },
        );
        assert!(seen.is_empty());
        assert_eq!(clock_calls, 1);
    }
}
