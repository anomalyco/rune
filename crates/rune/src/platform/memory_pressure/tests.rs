use std::sync::Arc;
use std::time::Duration;

use super::{
    DISPATCH_MEMORYPRESSURE_CRITICAL, DISPATCH_MEMORYPRESSURE_NORMAL,
    DISPATCH_MEMORYPRESSURE_WARN, MemInfo, MemoryPressure, POLL_RECOVERY_HOLD, PressureGate,
    PressureOutcome, PsiMemory, WARNING_COOLDOWN, classify_cgroup_memory, classify_macos_flags,
    classify_meminfo, classify_psi_memory, parse_cgroup_v2_path, parse_proc_meminfo,
    parse_proc_pressure_memory,
};
use crate::window::TypedWindowApp;
use crate::{App, AppSpec, Cx, Tx, WindowSpec, el};

#[test]
fn macos_flags_classify_normal_warn_critical_and_coalesced_masks() {
    assert_eq!(classify_macos_flags(0), None);
    assert_eq!(classify_macos_flags(0xF0), None);
    assert_eq!(
        classify_macos_flags(DISPATCH_MEMORYPRESSURE_NORMAL),
        Some(MemoryPressure::Normal)
    );
    assert_eq!(
        classify_macos_flags(DISPATCH_MEMORYPRESSURE_WARN),
        Some(MemoryPressure::Warning)
    );
    assert_eq!(
        classify_macos_flags(DISPATCH_MEMORYPRESSURE_CRITICAL),
        Some(MemoryPressure::Critical)
    );
    // Coalesced masks prefer the highest pressure severity.
    assert_eq!(
        classify_macos_flags(DISPATCH_MEMORYPRESSURE_NORMAL | DISPATCH_MEMORYPRESSURE_WARN),
        Some(MemoryPressure::Warning)
    );
    assert_eq!(
        classify_macos_flags(DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL),
        Some(MemoryPressure::Critical)
    );
    assert_eq!(
        classify_macos_flags(
            DISPATCH_MEMORYPRESSURE_NORMAL
                | DISPATCH_MEMORYPRESSURE_WARN
                | DISPATCH_MEMORYPRESSURE_CRITICAL
        ),
        Some(MemoryPressure::Critical)
    );
    assert!(!MemoryPressure::Normal.is_low());
    assert!(MemoryPressure::Warning.is_low());
    assert!(MemoryPressure::Critical.is_low());
}

#[test]
fn proc_meminfo_parses_and_classifies_thresholds_and_edge_cases() {
    let normal = "\
MemTotal:       16384000 kB
MemFree:         2000000 kB
MemAvailable:    4096000 kB
Buffers:          500000 kB
";
    assert_eq!(
        parse_proc_meminfo(normal),
        Some(MemInfo {
            total_kb: 16_384_000,
            available_kb: 4_096_000,
        })
    );
    assert_eq!(
        classify_meminfo(parse_proc_meminfo(normal).expect("normal meminfo")),
        MemoryPressure::Normal
    );

    // Exact 10% boundary stays Normal; below 10% is Warning.
    assert_eq!(
        classify_meminfo(MemInfo {
            total_kb: 1000,
            available_kb: 100,
        }),
        MemoryPressure::Normal
    );
    assert_eq!(
        classify_meminfo(MemInfo {
            total_kb: 1000,
            available_kb: 99,
        }),
        MemoryPressure::Warning
    );

    // Exact 5% boundary is Warning; below 5% is Critical.
    assert_eq!(
        classify_meminfo(MemInfo {
            total_kb: 1000,
            available_kb: 50,
        }),
        MemoryPressure::Warning
    );
    assert_eq!(
        classify_meminfo(MemInfo {
            total_kb: 1000,
            available_kb: 49,
        }),
        MemoryPressure::Critical
    );

    // Available exceeding total clamps cleanly; zero total or missing fields return None.
    assert_eq!(
        parse_proc_meminfo("MemTotal: 100 kB\nMemAvailable: 200 kB\n"),
        Some(MemInfo {
            total_kb: 100,
            available_kb: 100,
        })
    );
    assert_eq!(parse_proc_meminfo("MemTotal: 0 kB\nMemAvailable: 0 kB\n"), None);
    assert_eq!(parse_proc_meminfo("MemTotal: 16384000 kB\nMemFree: 500 kB\n"), None);
    assert_eq!(parse_proc_meminfo(""), None);
}

#[test]
fn proc_pressure_memory_parses_psi_lines_and_classifies_thresholds() {
    let calm = "\
some avg10=0.45 avg60=0.10 avg300=0.00 total=1234
full avg10=0.00 avg60=0.00 avg300=0.00 total=0
";
    assert_eq!(
        parse_proc_pressure_memory(calm),
        Some(PsiMemory {
            some_avg10: 0.45,
            full_avg10: 0.0,
        })
    );
    assert_eq!(
        classify_psi_memory(parse_proc_pressure_memory(calm).expect("calm psi")),
        MemoryPressure::Normal
    );

    let warn_some = "\
some avg10=12.50 avg60=4.00 avg300=1.00 total=50000
full avg10=0.50 avg60=0.10 avg300=0.00 total=1000
";
    assert_eq!(
        classify_psi_memory(parse_proc_pressure_memory(warn_some).expect("warn some")),
        MemoryPressure::Warning
    );

    let warn_full = "\
some avg10=5.00 avg60=2.00 avg300=0.50 total=20000
full avg10=2.50 avg60=1.00 avg300=0.20 total=9000
";
    assert_eq!(
        classify_psi_memory(parse_proc_pressure_memory(warn_full).expect("warn full")),
        MemoryPressure::Warning
    );

    let crit_full = "\
some avg10=25.00 avg60=12.00 avg300=5.00 total=120000
full avg10=10.00 avg60=4.00 avg300=1.00 total=40000
";
    assert_eq!(
        classify_psi_memory(parse_proc_pressure_memory(crit_full).expect("crit full")),
        MemoryPressure::Critical
    );

    let crit_some = "some avg10=42.00 avg60=20.00 avg300=8.00 total=999999\n";
    assert_eq!(
        classify_psi_memory(parse_proc_pressure_memory(crit_some).expect("crit some")),
        MemoryPressure::Critical
    );

    // Rejects NaN, negative, empty, and malformed content.
    assert_eq!(parse_proc_pressure_memory("some avg10=NaN\nfull avg10=-1.0\n"), None);
    assert_eq!(parse_proc_pressure_memory("garbage without avg"), None);
    assert_eq!(parse_proc_pressure_memory(""), None);
}

#[test]
fn cgroup_v2_path_and_memory_limit_classification() {
    assert_eq!(
        parse_cgroup_v2_path("0::/user.slice/user-1000.slice/app.scope\n"),
        Some("/user.slice/user-1000.slice/app.scope")
    );
    assert_eq!(parse_cgroup_v2_path("0::/\n"), Some("/"));
    assert_eq!(parse_cgroup_v2_path("0::\n"), None);
    assert_eq!(parse_cgroup_v2_path("0::/../escape\n"), None);
    assert_eq!(parse_cgroup_v2_path("1:memory:/legacy\n"), None);

    assert_eq!(classify_cgroup_memory("100000\n", "max\n"), None);
    assert_eq!(classify_cgroup_memory("100000\n", "0\n"), None);
    assert_eq!(
        classify_cgroup_memory("500\n", "1000\n"),
        Some(MemoryPressure::Normal)
    );
    assert_eq!(
        classify_cgroup_memory("920\n", "1000\n"),
        Some(MemoryPressure::Warning)
    );
    assert_eq!(
        classify_cgroup_memory("960\n", "1000\n"),
        Some(MemoryPressure::Critical)
    );
    assert_eq!(
        classify_cgroup_memory("1100\n", "1000\n"),
        Some(MemoryPressure::Critical)
    );
}

#[test]
fn pressure_gate_event_driven_fires_on_entry_and_escalation_without_spam() {
    let t0 = crate::time::now();
    let mut gate = PressureGate::new(WARNING_COOLDOWN, Duration::ZERO);

    assert_eq!(
        gate.observe(MemoryPressure::Normal, t0),
        PressureOutcome {
            low_memory: false,
            fire_warning: false,
        }
    );

    // Normal -> Warning fires once.
    let t1 = t0 + Duration::from_secs(1);
    assert_eq!(
        gate.observe(MemoryPressure::Warning, t1),
        PressureOutcome {
            low_memory: true,
            fire_warning: true,
        }
    );
    assert_eq!(gate.level(), MemoryPressure::Warning);

    // Sustained Warning never re-fires, even well past cooldown.
    for sec in [2u64, 5, 15, 30] {
        assert_eq!(
            gate.observe(MemoryPressure::Warning, t0 + Duration::from_secs(sec)),
            PressureOutcome {
                low_memory: true,
                fire_warning: false,
            }
        );
    }

    // First escalation Warning -> Critical fires once immediately.
    let t_crit = t0 + Duration::from_secs(31);
    assert_eq!(
        gate.observe(MemoryPressure::Critical, t_crit),
        PressureOutcome {
            low_memory: true,
            fire_warning: true,
        }
    );
    assert_eq!(gate.level(), MemoryPressure::Critical);

    // Oscillating Critical <-> Warning within the same episode never spams.
    assert_eq!(
        gate.observe(MemoryPressure::Warning, t_crit + Duration::from_secs(1)),
        PressureOutcome {
            low_memory: true,
            fire_warning: false,
        }
    );
    assert_eq!(
        gate.observe(MemoryPressure::Critical, t_crit + Duration::from_secs(2)),
        PressureOutcome {
            low_memory: true,
            fire_warning: false,
        }
    );

    // Event-driven Normal clears low_memory immediately.
    let t_norm = t_crit + Duration::from_secs(3);
    assert_eq!(
        gate.observe(MemoryPressure::Normal, t_norm),
        PressureOutcome {
            low_memory: false,
            fire_warning: false,
        }
    );

    // Flapping back into Warning within cooldown sets low_memory without re-firing warning.
    let t_flap = t_crit + Duration::from_secs(5);
    assert_eq!(
        gate.observe(MemoryPressure::Warning, t_flap),
        PressureOutcome {
            low_memory: true,
            fire_warning: false,
        }
    );

    // Recovering and re-entering after cooldown fires again.
    let t_clear = t_crit + Duration::from_secs(6);
    assert!(!gate.observe(MemoryPressure::Normal, t_clear).low_memory);
    let t_next = t_crit + WARNING_COOLDOWN;
    assert_eq!(
        gate.observe(MemoryPressure::Warning, t_next),
        PressureOutcome {
            low_memory: true,
            fire_warning: true,
        }
    );
}

#[test]
fn pressure_gate_polled_hysteresis_absorbs_threshold_oscillation() {
    let t0 = crate::time::now();
    let mut gate = PressureGate::new(WARNING_COOLDOWN, POLL_RECOVERY_HOLD);

    // Enter Warning at t0 -> fires once.
    assert_eq!(
        gate.observe(MemoryPressure::Warning, t0),
        PressureOutcome {
            low_memory: true,
            fire_warning: true,
        }
    );

    // Brief Normal dip shorter than POLL_RECOVERY_HOLD stays low_memory and does not reset episode.
    assert_eq!(
        gate.observe(MemoryPressure::Normal, t0 + Duration::from_secs(2)),
        PressureOutcome {
            low_memory: true,
            fire_warning: false,
        }
    );
    assert_eq!(
        gate.observe(MemoryPressure::Warning, t0 + Duration::from_secs(4)),
        PressureOutcome {
            low_memory: true,
            fire_warning: false,
        }
    );

    // Sustained Normal samples spanning POLL_RECOVERY_HOLD clear low_memory cleanly.
    let rec_start = t0 + Duration::from_secs(6);
    assert!(gate.observe(MemoryPressure::Normal, rec_start).low_memory);
    assert!(
        gate.observe(
            MemoryPressure::Normal,
            rec_start + POLL_RECOVERY_HOLD - Duration::from_millis(1)
        )
        .low_memory
    );
    assert_eq!(
        gate.observe(MemoryPressure::Normal, rec_start + POLL_RECOVERY_HOLD),
        PressureOutcome {
            low_memory: false,
            fire_warning: false,
        }
    );

    // Re-entering Warning after cooldown fires once again.
    let reenter = rec_start + POLL_RECOVERY_HOLD + Duration::from_secs(1);
    assert_eq!(
        gate.observe(MemoryPressure::Warning, reenter),
        PressureOutcome {
            low_memory: true,
            fire_warning: true,
        }
    );
}

#[derive(Default)]
struct PressureHookState {
    log: Vec<&'static str>,
    dirty_on_warn: bool,
}

fn empty_view(_: &PressureHookState, _: &mut Cx<PressureHookState>) -> crate::El {
    el().size(120.0, 80.0)
}

fn rest_hook(s: &mut PressureHookState, _: &mut Tx) -> bool {
    s.log.push("on_rest");
    false
}

fn warn_hook(s: &mut PressureHookState, _: &mut Tx) -> bool {
    s.log.push("on_memory_warning");
    s.dirty_on_warn
}

#[test]
fn desktop_memory_warning_app_runs_on_rest_before_on_memory_warning_and_gates_redraw() {
    let spec = AppSpec::new(
        "Pressure",
        (120.0, 80.0),
        PressureHookState::default,
        empty_view,
    );
    let app = App::new(spec)
        .on_rest(rest_hook)
        .on_memory_warning(warn_hook);
    let mut win = TypedWindowApp::from_app(app, Arc::new(|| {}));

    // Visible window, hooks return false -> runs in order, no redraw requested.
    assert!(
        !crate::window::memory_warning_app(&mut win, false, false),
        "clean hooks must not request a redraw"
    );
    win.rt.with_state_mut(|s| {
        assert_eq!(s.log, vec!["on_rest", "on_memory_warning"]);
        s.log.clear();
        s.dirty_on_warn = true;
    });

    // Visible window, on_memory_warning returns true -> requests redraw.
    assert!(
        crate::window::memory_warning_app(&mut win, false, false),
        "visible dirty on_memory_warning must request a redraw"
    );
    win.rt.with_state_mut(|s| {
        assert_eq!(s.log, vec!["on_rest", "on_memory_warning"]);
        s.log.clear();
    });

    // Unseen window (all == true): still runs both hooks, but suppresses redraw while hidden.
    assert!(
        !crate::window::memory_warning_app(&mut win, true, false),
        "unseen window must not request a redraw while hidden"
    );
    win.rt.with_state_mut(|s| {
        assert_eq!(s.log, vec!["on_rest", "on_memory_warning"]);
    });

    // WindowSpec::on_memory_warning forwards cleanly into TypedWindowApp.
    let ws = WindowSpec::new(
        "secondary",
        AppSpec::new("S", (120.0, 80.0), PressureHookState::default, empty_view),
    )
    .on_memory_warning(warn_hook);
    let mut ws_win = TypedWindowApp::from_app(ws.app, Arc::new(|| {}));
    assert!(!crate::window::memory_warning_app(&mut ws_win, false, false));
    ws_win.rt.with_state_mut(|s| {
        assert_eq!(s.log, vec!["on_memory_warning"]);
    });
}
