use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::{Cx, El, Env, Runtime, col, memo, text};

#[test]
fn public_system_hour_cycle_is_consistent_and_thread_safe() {
    let cycle = crate::system_hour_cycle();
    assert_eq!(cycle.is_24_hour(), !cycle.is_12_hour());
    assert_eq!(cached(), cycle);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let worker = std::thread::spawn(crate::system_hour_cycle).join().unwrap();
        assert_eq!(worker, cycle);
    }
}

#[cfg(target_os = "windows")]
#[test]
fn windows_locale_time_format_reads_user_default() {
    const LOCALE_STIMEFORMAT: u32 = 0x0000_1003;
    let fmt = read_windows_locale_info(LOCALE_STIMEFORMAT)
        .expect("GetLocaleInfoEx(LOCALE_STIMEFORMAT) must succeed on Windows");
    assert!(!fmt.is_empty());
    let parsed = rune_core::hour_cycle::from_windows_time_format(&fmt);
    assert!(parsed.is_some(), "Windows LOCALE_STIMEFORMAT {fmt:?} should contain H or h");
    assert_eq!(read_windows_hour_cycle(), parsed.unwrap());
}

#[test]
fn android_hour_cycle_store_syncs_live_into_runtime_and_cx() {
    let _guard = ANDROID_HOUR_CYCLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_android_hour_cycle();

    // Before first Android JNI sync, resolution uses the fallback.
    assert_eq!(android_hour_cycle(), None);
    assert_eq!(android_platform_hour_cycle(|| HourCycle::H24), HourCycle::H24);
    assert_eq!(android_platform_hour_cycle(|| HourCycle::H12), HourCycle::H12);

    // DateFormat.is24HourFormat(context) == false -> H12.
    assert_eq!(set_android_is_24_hour(false), HourCycle::H12);
    assert_eq!(android_hour_cycle(), Some(HourCycle::H12));
    assert_eq!(android_platform_hour_cycle(|| HourCycle::H24), HourCycle::H12);

    #[derive(Default)]
    struct Seen {
        cycle: Cell<HourCycle>,
        uses_24: Cell<bool>,
        memo_builds: Cell<usize>,
    }

    fn view(s: &Rc<Seen>, cx: &mut Cx<Rc<Seen>>) -> El {
        s.cycle.set(cx.system_hour_cycle());
        s.uses_24.set(cx.uses_24_hour_time());
        let label = memo("hc", 1u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            text(if cx.uses_24_hour_time() { "24h" } else { "12h" })
        });
        col().size(160.0, 60.0).child(label)
    }

    let seen = Rc::new(Seen::default());
    let mut rt = Runtime::new(Rc::clone(&seen), view, (160.0, 60.0), Env::default());
    rt.core_mut().sync_os_hour_cycle(android_platform_hour_cycle(|| HourCycle::H24));
    rt.frame(0.0);
    assert_eq!(seen.cycle.get(), HourCycle::H12);
    assert!(!seen.uses_24.get());
    assert_eq!(seen.memo_builds.get(), 1);

    // Live toggle of "Use 24-hour format" on Android -> H24 without restart.
    let updated = set_android_is_24_hour(true);
    assert_eq!(updated, HourCycle::H24);
    assert!(rt.core_mut().sync_os_hour_cycle(updated));
    assert!(rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!(seen.cycle.get(), HourCycle::H24);
    assert!(seen.uses_24.get());
    assert_eq!(seen.memo_builds.get(), 2);

    clear_android_hour_cycle();
}

#[test]
fn android_rune_view_seeds_and_refreshes_is24hour_format() {
    let view_src = include_str!("../../android/src/main/java/dev/rune/RuneView.kt");
    assert!(
        view_src.contains("DateFormat.is24HourFormat(context)"),
        "RuneView must read android.text.format.DateFormat.is24HourFormat(context)",
    );
    assert!(
        view_src.contains("Intent.ACTION_TIME_CHANGED"),
        "RuneView must listen for Intent.ACTION_TIME_CHANGED broadcasts",
    );
    assert!(
        view_src.contains("Settings.System.TIME_12_24"),
        "RuneView must observe Settings.System.TIME_12_24",
    );
    assert!(
        view_src.contains("private external fun nativeSetHourCycle(is24Hour: Boolean)"),
        "RuneView must declare nativeSetHourCycle JNI method",
    );
    let init_start = view_src.find("init {").expect("RuneView init block");
    let init_end = view_src[init_start..]
        .find("override fun onAttachedToWindow()")
        .expect("onAttachedToWindow after init");
    let init_body = &view_src[init_start..init_start + init_end];
    let native_init_pos = init_body.find("nativeInit(").expect("nativeInit in init");
    let first_sync = init_body.find("syncHourCycle()").expect("pre-nativeInit syncHourCycle");
    let last_sync = init_body.rfind("syncHourCycle()").expect("post-nativeInit syncHourCycle");
    assert!(
        first_sync < native_init_pos && last_sync > native_init_pos,
        "RuneView.init must seed hour cycle before nativeInit and resync after",
    );
}
