//! Native ABBA 50 ms stall-check driver for the `independent_present` example.
//!
//! Runs 3 ABBA blocks (12 trials) comparing a helper-thread 50 ms sleep (control) against a
//! UI-thread 50 ms sleep (`AppHandle::update_if` returning `false`). With `--single-layer`,
//! renders one opaque direct retained card opted into `RetainedLayerSpec::with_independent_present`
//! and omits `App::on_frame_drawn` so macOS direct Metal can grant its off-UI-thread `PoseOnly`
//! lease while collecting pose IDs and translations from `on_frame_encoded` + `on_frame_presented`.
//! Without `--single-layer`, keeps the original two-card + list + `on_frame_drawn` scene as the
//! host-fallback control.

use std::collections::{HashMap, HashSet};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use rune::present::{
    ArmSummary, EncodedAttempt, FeedbackAvailability, FrameId, PresentBridge, PresentFeedback,
    RetainedLayerId, StallTrialWindow, WorkerSample, analyze_stall_trial, summarize_arm,
};
use rune::time::Instant;
use rune::{App, AppHandle, FrameOutcome, Runtime};

use super::{DemoState, STALL_DURATION, app_spec};

const ABBA_BLOCK: [bool; 4] = [false, true, true, false];
const ABBA_BLOCKS: usize = 3;
const EXPECTED_TRIALS: usize = ABBA_BLOCKS * ABBA_BLOCK.len();
const EXPECTED_PER_ARM: usize = EXPECTED_TRIALS / 2;
const TRACKED_LAYER: RetainedLayerId = RetainedLayerId(1);

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[inline]
fn norm_x_bits(x: f32) -> u32 {
    if x == 0.0 { 0.0f32.to_bits() } else { x.to_bits() }
}

struct Trial {
    block_ui: bool,
    start: Instant,
    end: Instant,
    actual_cb: Duration,
    window_s: Option<(f64, f64)>,
    ev_before: u64,
    ev_after: Option<u64>,
    missed_before: u64,
    missed_after: Option<u64>,
    moved: bool,
}

#[derive(Default)]
struct Recorder {
    ready: bool,
    threaded: bool,
    refresh_hz: Option<f64>,
    drawn_total: u64,
    pending: HashSet<u64>,
    last_fid: u64,
    last_submitted: u64,
    last_raw_evictions: u64,
    ring_evictions: u64,
    missed_worker_samples: u64,
    samples: Vec<WorkerSample>,
    attempts: Vec<EncodedAttempt>,
    feedback: HashMap<u64, PresentFeedback>,
    any_fb: bool,
    back_x: Option<f32>,
    flip_x: Option<f32>,
    moved: bool,
    trials: Vec<Trial>,
}

impl Recorder {
    fn note_pose_x(&mut self, x: f32) {
        self.back_x = Some(x);
        if let Some(x0) = self.flip_x
            && (x - x0).abs() > 0.01
        {
            self.moved = true;
        }
    }

    fn harvest(&mut self, rt: &Runtime<DemoState>) {
        self.threaded |= rt.present_is_threaded();
        if let Some((rect, _)) = rt.presented("card_back") {
            self.note_pose_x(rect[0]);
        }
        let stats = rt.present_stats();
        let stats_submitted = stats.as_ref().map(|st| st.submitted_frames);
        if let Some(raw_ev) = stats.as_ref().map(|st| st.history_evictions) {
            let delta = if raw_ev >= self.last_raw_evictions {
                raw_ev - self.last_raw_evictions
            } else {
                raw_ev
            };
            self.ring_evictions = self.ring_evictions.saturating_add(delta);
            self.last_raw_evictions = raw_ev;
        }
        let latest = rt.present_latest_frame();
        if let Some(sub) = stats_submitted
            && sub < self.last_submitted
        {
            self.last_submitted = 0;
            self.last_fid = 0;
        }
        let (mut harvested, mut missing_ids) = (0u64, 0u64);
        let has_latest = latest.is_some();
        if let Some(latest) = latest {
            let top = latest.frame_id.0;
            if top < self.last_fid {
                self.last_fid = 0;
                self.last_submitted = 0;
            }
            if top > self.last_fid {
                for raw in (self.last_fid + 1)..=top {
                    let frame = if raw == top {
                        Some(Arc::clone(&latest))
                    } else {
                        rt.present_frame(FrameId(raw))
                    };
                    if let Some(f) = frame {
                        harvested = harvested.saturating_add(1);
                        if let Some(l) = f.layer(TRACKED_LAYER) {
                            self.samples.push(WorkerSample {
                                frame_id: f.frame_id,
                                sample_time_s: f.timing.sample_time_s,
                                translation_x_bits: norm_x_bits(l.translation.x),
                            });
                        }
                    } else {
                        missing_ids = missing_ids.saturating_add(1);
                    }
                }
                self.last_fid = top;
            }
        }
        let submitted_delta = stats_submitted.map_or(0, |sub| sub.saturating_sub(self.last_submitted));
        let missed_now = missing_ids.max(submitted_delta.saturating_sub(harvested));
        self.missed_worker_samples = self.missed_worker_samples.saturating_add(missed_now);
        if !has_latest && missed_now > 0 {
            self.last_fid = self.last_fid.saturating_add(missed_now);
        }
        let advanced = self
            .last_submitted
            .saturating_add(harvested)
            .saturating_add(missed_now);
        self.last_submitted = stats_submitted.map_or(advanced, |sub| advanced.max(sub));

        let now = rune::time::now();
        for t in &mut self.trials {
            if now >= t.end {
                if t.window_s.is_none()
                    && let (Some(a), Some(b)) =
                        (rt.present_secs_for_instant(t.start), rt.present_secs_for_instant(t.end))
                {
                    t.window_s = Some((a, b));
                }
                if t.ev_after.is_none() && t.window_s.is_some() {
                    t.ev_after = Some(self.ring_evictions);
                    t.missed_after = Some(self.missed_worker_samples);
                }
            }
        }
    }
}

fn lock(rec: &Mutex<Recorder>) -> MutexGuard<'_, Recorder> {
    rec.lock().unwrap_or_else(PoisonError::into_inner)
}

fn recv_wait<T>(rx: &mpsc::Receiver<T>, exited: &AtomicBool) -> Option<T> {
    let deadline = rune::time::now() + ms(5_000);
    while !exited.load(Ordering::Acquire) {
        let wait = deadline.saturating_duration_since(rune::time::now()).min(ms(25));
        match rx.recv_timeout(wait) {
            Ok(v) => return Some(v),
            Err(mpsc::RecvTimeoutError::Timeout) if rune::time::now() < deadline => {}
            Err(_) => return None,
        }
    }
    None
}

fn wait_ready(
    h: &AppHandle<DemoState>,
    rec: &Mutex<Recorder>,
    cv: &Condvar,
    exited: &AtomicBool,
) -> bool {
    let deadline = rune::time::now() + ms(5_000);
    while !exited.load(Ordering::Acquire) && h.window_error().is_none() {
        let guard = lock(rec);
        if guard.ready {
            return true;
        }
        let now = rune::time::now();
        if now >= deadline {
            drop(guard);
            eprintln!("stall-check: timed out waiting for on_ready");
            return false;
        }
        let wait = deadline.saturating_duration_since(now).min(ms(25));
        drop(cv.wait_timeout(guard, wait).unwrap_or_else(PoisonError::into_inner));
    }
    false
}

fn drive(
    h: AppHandle<DemoState>,
    rec: Arc<Mutex<Recorder>>,
    cv: Arc<Condvar>,
    exited: Arc<AtomicBool>,
) {
    if !wait_ready(&h, &rec, &cv, &exited) {
        h.quit();
        return;
    }
    std::thread::sleep(ms(1_800));
    for block_ui in ABBA_BLOCK.into_iter().cycle().take(EXPECTED_TRIALS) {
        let (tx, rx) = mpsc::channel();
        let rf = Arc::clone(&rec);
        h.update(move |s, _| {
            s.swapped = !s.swapped;
            {
                let mut g = lock(&rf);
                g.flip_x = g.back_x;
                g.moved = false;
            }
            tx.send(()).ok();
        });
        if recv_wait(&rx, &exited).is_none() {
            h.quit();
            return;
        }
        std::thread::sleep(ms(95));
        let (tx, rx) = mpsc::channel();
        let rt = Arc::clone(&rec);
        h.update_if(move |_, _| {
            let start = rune::time::now();
            let (ev_before, missed_before, moved) = {
                let g = lock(&rt);
                (g.ring_evictions, g.missed_worker_samples, g.moved)
            };
            if block_ui {
                std::thread::sleep(STALL_DURATION);
            }
            let cb = rune::time::now().saturating_duration_since(start);
            tx.send((start, cb, ev_before, missed_before, moved)).ok();
            false
        });
        let Some((start, actual_cb, ev_before, missed_before, moved)) = recv_wait(&rx, &exited)
        else {
            h.quit();
            return;
        };
        if !block_ui {
            std::thread::sleep(STALL_DURATION);
        }
        lock(&rec).trials.push(Trial {
            block_ui,
            start,
            end: start + STALL_DURATION,
            actual_cb,
            window_s: None,
            ev_before,
            ev_after: None,
            missed_before,
            missed_after: None,
            moved,
        });
        std::thread::sleep(ms(850));
    }
    h.wake();
    let drain_end = rune::time::now() + ms(400);
    while rune::time::now() < drain_end && !exited.load(Ordering::Acquire) {
        let done = {
            let g = lock(&rec);
            g.any_fb && g.pending.is_empty()
        };
        if done {
            break;
        }
        std::thread::sleep(ms(10));
        h.wake();
    }
    h.quit();
}

fn fmt_ms(v: Option<f64>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |x| format!("{x:.2}ms"))
}

fn fmt_rng(v: Option<(f64, f64)>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |(a, b)| format!("[{a:.2}..{b:.2}]ms"))
}

fn print_arm(label: &str, a: &ArmSummary, moved: usize, missed: u64) {
    let dr = a
        .drawn_range
        .map_or_else(|| "n/a".to_owned(), |(lo, hi)| format!("[{lo}..{hi}]"));
    let resolved_s1 = a.resolved_stage1_trials();
    let s1 = if resolved_s1 == 0 {
        format!("n/a (unresolved={}/{})", a.unresolved_stage1, a.trials)
    } else if a.unresolved_stage1 > 0 {
        format!(
            "w={} x={} ev={} missed_worker_samples={missed} ({}/{} resolved, {} unresolved)",
            a.total_worker_samples,
            a.total_worker_distinct_x,
            a.total_worker_evictions,
            resolved_s1,
            a.trials,
            a.unresolved_stage1
        )
    } else {
        format!(
            "w={} x={} ev={} missed_worker_samples={missed}",
            a.total_worker_samples, a.total_worker_distinct_x, a.total_worker_evictions
        )
    };
    println!(
        "{label}: trials={} moved={moved}/{} cb={} {} | s1 {s1} | s2 d={} {dr}/trial u={} sk={}(t={},c={},s={},o={})",
        a.trials,
        a.trials,
        fmt_ms(a.actual_callback_ms_median),
        fmt_rng(a.actual_callback_ms_range),
        a.total_drawn,
        a.total_unchanged,
        a.total_skipped(),
        a.total_skipped_timeout,
        a.total_skipped_covered,
        a.total_skipped_surface,
        a.total_skipped_other,
    );
    if a.feedback_availability == FeedbackAvailability::Unavailable {
        println!("  s3 presented: n/a");
    } else {
        println!(
            "  s3 presented: pre={} post={} chg={} none={} unrep={} gap={} {} clean={} {} ({}/{}) fresh={} {}",
            a.total_pre_entry_positive_presents,
            a.total_post_entry_positive_presents,
            a.total_post_entry_changed_positive_presents,
            a.total_drawn_none_reported,
            a.total_drawn_unreported,
            fmt_ms(a.largest_gap_ms_median),
            fmt_rng(a.largest_gap_ms_range),
            fmt_ms(a.clean_gap_ms_median),
            fmt_rng(a.clean_gap_ms_range),
            a.clean_gap_trials,
            a.trials,
            fmt_ms(a.first_fresh_present_ms_median),
            fmt_rng(a.first_fresh_present_ms_range),
        );
    }
}

const MISSING_BRIDGE_ERROR: &str = "stall-check: --stall-check requires the retained presentation bridge (`PresentBridge::ENABLED` is false); rebuild with `--features layer-effects` (or omit `--no-default-features`). Use `--summary` without `layer-effects`.";

fn check_bridge_enabled(bridge_enabled: bool) -> Result<(), &'static str> {
    if bridge_enabled {
        Ok(())
    } else {
        Err(MISSING_BRIDGE_ERROR)
    }
}

#[inline]
fn initial_threaded(bridge_enabled: bool, single_layer: bool) -> bool {
    bridge_enabled && single_layer
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotionStatus {
    /// At least one trial moved before the pause in both arms.
    Observed,
    /// Pre-pause motion occurred in only one of the two arms.
    Partial,
    /// Zero trials moved before the pause in either arm.
    None,
}

#[inline]
fn classify_motion(helper_moving: usize, ui_moving: usize) -> MotionStatus {
    match (helper_moving > 0, ui_moving > 0) {
        (true, true) => MotionStatus::Observed,
        (false, false) => MotionStatus::None,
        _ => MotionStatus::Partial,
    }
}

fn format_motion_summary(
    helper_moving: usize,
    helper_trials: usize,
    ui_moving: usize,
    ui_trials: usize,
) -> String {
    match classify_motion(helper_moving, ui_moving) {
        MotionStatus::Observed => format!(
            "pre-pause motion: observed (helper_moving={helper_moving}/{helper_trials}, ui_moving={ui_moving}/{ui_trials})"
        ),
        MotionStatus::Partial => format!(
            "pre-pause motion: inconclusive: motion observed in only one arm (helper_moving={helper_moving}/{helper_trials}, ui_moving={ui_moving}/{ui_trials})"
        ),
        MotionStatus::None => format!(
            "pre-pause motion: inconclusive: no pre-pause motion observed (helper_moving={helper_moving}/{helper_trials}, ui_moving={ui_moving}/{ui_trials})"
        ),
    }
}

pub fn run(single_layer: bool) -> ExitCode {
    if let Err(msg) = check_bridge_enabled(PresentBridge::ENABLED) {
        eprintln!("{msg}");
        return ExitCode::FAILURE;
    }
    rune::orderly_exit();
    let rec = Arc::new(Mutex::new(Recorder {
        threaded: initial_threaded(PresentBridge::ENABLED, single_layer),
        ..Recorder::default()
    }));
    let cv = Arc::new(Condvar::new());
    let exited = Arc::new(AtomicBool::new(false));
    let (r0, cv0, r1, r2, r3) = (
        Arc::clone(&rec),
        Arc::clone(&cv),
        Arc::clone(&rec),
        Arc::clone(&rec),
        Arc::clone(&rec),
    );
    let mut app = App::new(app_spec(single_layer))
        .on_ready(move |_| {
            lock(&r0).ready = true;
            cv0.notify_all();
        })
        .on_frame_encoded(move |f| {
            let mut g = lock(&r1);
            if g.refresh_hz.is_none() {
                g.refresh_hz = f.refresh_hz();
            }
            if single_layer && let Some(tx) = f.presented_translation() {
                g.note_pose_x(tx.x);
            }
            if f.outcome() == FrameOutcome::Drawn {
                g.drawn_total = g.drawn_total.saturating_add(1);
                if !g.feedback.contains_key(&f.seq()) {
                    g.pending.insert(f.seq());
                }
            }
            g.attempts.push(EncodedAttempt {
                seq: f.seq(),
                at: f.at(),
                outcome: f.outcome(),
                skipped: f.skipped(),
                present_frame_id: f.present_frame_id(),
                drawable_seq: f.drawable_seq(),
                translation_x_bits: f.presented_translation().map(|v| norm_x_bits(v.x)),
            });
        })
        .on_frame_presented(move |p| {
            let fb = p
                .presented_at()
                .map_or(PresentFeedback::NoneReported, PresentFeedback::Positive);
            let mut g = lock(&r2);
            g.any_fb = true;
            g.pending.remove(&p.seq());
            g.feedback.insert(p.seq(), fb);
        });
    if !single_layer {
        app = app.on_frame_drawn(move |rt| lock(&r3).harvest(rt));
    }
    let handle = app.handle();
    let (hh, rh, cvh, exh) = (
        handle.clone(),
        Arc::clone(&rec),
        Arc::clone(&cv),
        Arc::clone(&exited),
    );
    let helper = std::thread::spawn(move || drive(hh, rh, cvh, exh));
    app.run();
    exited.store(true, Ordering::Release);
    cv.notify_all();
    let helper_panicked = match helper.join() {
        Ok(()) => false,
        Err(err) => {
            eprintln!("stall-check: helper thread panicked: {err:?}");
            true
        }
    };
    if let Some(err) = handle.window_error() {
        eprintln!("stall-check: window error: {err}");
        return ExitCode::FAILURE;
    }
    let g = lock(&rec);
    let hz = g
        .refresh_hz
        .map_or_else(|| "n/a".to_owned(), |v| format!("{v:.2}Hz"));
    let fb_tag = if g.any_fb { "available" } else { "n/a" };
    let mode = if single_layer { "single-layer" } else { "multi-card" };
    let helper_n = g.trials.iter().filter(|t| !t.block_ui).count();
    let ui_n = g.trials.len().saturating_sub(helper_n);
    let complete = g.ready
        && !helper_panicked
        && g.trials.len() == EXPECTED_TRIALS
        && helper_n == EXPECTED_PER_ARM
        && ui_n == EXPECTED_PER_ARM;
    if complete {
        println!(
            "stall-check (50ms, {mode}): trials={} ({}xABBA) threaded={} refresh={hz} drawn={} fb={fb_tag}",
            g.trials.len(),
            ABBA_BLOCKS,
            g.threaded,
            g.drawn_total
        );
    } else {
        eprintln!(
            "stall-check ({mode}): INCOMPLETE RUN ({}/{} trials; helper={}/{}, ui={}/{}, ready={}) threaded={} refresh={hz} drawn={} fb={fb_tag}",
            g.trials.len(),
            EXPECTED_TRIALS,
            helper_n,
            EXPECTED_PER_ARM,
            ui_n,
            EXPECTED_PER_ARM,
            g.ready,
            g.threaded,
            g.drawn_total
        );
    }
    let (mut ctrl, mut stall, mut cm, mut sm, mut c_miss, mut s_miss) =
        (Vec::new(), Vec::new(), 0, 0, 0u64, 0u64);
    for (i, t) in g.trials.iter().enumerate() {
        let (start_s, end_s) = match t.window_s {
            Some((a, b)) => (Some(a), Some(b)),
            None => (None, None),
        };
        let win = StallTrialWindow {
            start: t.start,
            nominal_duration: STALL_DURATION,
            actual_callback: t.actual_cb,
            start_s,
            end_s,
            evicted_before: t.ev_before,
            evicted_after: t.ev_after,
        };
        let s = analyze_stall_trial(&win, &g.samples, &g.attempts, &g.feedback);
        let missed = t.missed_after.map_or(0, |a| a.saturating_sub(t.missed_before));
        let tag = if t.block_ui { "ui-sleep" } else { "helper  " };
        let s1 = if s.unresolved_stage1 {
            "n/a".to_owned()
        } else {
            format!(
                "w={} x={} ev={} missed={missed}",
                s.worker_samples, s.worker_distinct_x, s.worker_evictions
            )
        };
        let unk = if s.has_unknown_between_positives { "*" } else { "" };
        let s3 = if s.feedback_availability == FeedbackAvailability::Unavailable {
            "n/a".to_owned()
        } else {
            format!(
                "pre={} post={} chg={} none={} unrep={} gap={}{unk} fresh={}",
                s.pre_entry_positive_presents,
                s.post_entry_positive_presents,
                s.post_entry_changed_positive_presents,
                s.drawn_none_reported,
                s.drawn_unreported,
                fmt_ms(s.largest_positive_gap_ms),
                fmt_ms(s.first_fresh_present_ms)
            )
        };
        println!(
            "  #{:02} [{tag}] moved={} cb={:.2}ms | s1 {s1} | s2 d={} u={} sk={} | s3 {s3}",
            i + 1,
            t.moved,
            s.actual_callback_ms,
            s.drawn,
            s.unchanged,
            s.skipped_total()
        );
        if t.block_ui {
            sm += usize::from(t.moved);
            if !s.unresolved_stage1 {
                s_miss = s_miss.saturating_add(missed);
            }
            stall.push(s);
        } else {
            cm += usize::from(t.moved);
            if !s.unresolved_stage1 {
                c_miss = c_miss.saturating_add(missed);
            }
            ctrl.push(s);
        }
    }
    if !complete {
        return ExitCode::FAILURE;
    }
    print_arm("helper-sleep", &summarize_arm(&ctrl), cm, c_miss);
    print_arm("ui-sleep    ", &summarize_arm(&stall), sm, s_miss);
    println!("{}", format_motion_summary(cm, helper_n, sm, ui_n));
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::{
        MotionStatus, check_bridge_enabled, classify_motion, format_motion_summary,
        initial_threaded,
    };

    #[test]
    fn bridge_guard_reports_disabled_bridge_with_rebuild_hint() {
        assert!(check_bridge_enabled(true).is_ok());
        let err = check_bridge_enabled(false).expect_err("disabled bridge must fail");
        assert!(err.contains("layer-effects"), "missing feature hint: {err}");
        assert!(err.contains("--no-default-features"), "missing default-features hint: {err}");
    }

    #[test]
    fn initial_threaded_requires_enabled_bridge_and_single_layer() {
        assert!(!initial_threaded(false, false));
        assert!(!initial_threaded(false, true));
        assert!(!initial_threaded(true, false));
        assert!(initial_threaded(true, true));
    }

    #[test]
    fn motion_summary_distinguishes_observed_partial_and_inert_runs() {
        assert_eq!(classify_motion(6, 6), MotionStatus::Observed);
        assert_eq!(classify_motion(1, 3), MotionStatus::Observed);
        assert_eq!(classify_motion(6, 0), MotionStatus::Partial);
        assert_eq!(classify_motion(0, 2), MotionStatus::Partial);
        assert_eq!(classify_motion(0, 0), MotionStatus::None);

        let ok = format_motion_summary(6, 6, 6, 6);
        assert!(ok.contains("observed") && !ok.contains("inconclusive"), "{ok}");
        assert!(ok.contains("helper_moving=6/6") && ok.contains("ui_moving=6/6"), "{ok}");

        let partial = format_motion_summary(4, 6, 0, 6);
        assert!(partial.contains("inconclusive"), "{partial}");
        assert!(partial.contains("helper_moving=4/6") && partial.contains("ui_moving=0/6"), "{partial}");

        let none = format_motion_summary(0, 6, 0, 6);
        assert!(none.contains("inconclusive: no pre-pause motion observed"), "{none}");
        assert!(none.contains("helper_moving=0/6") && none.contains("ui_moving=0/6"), "{none}");
    }
}