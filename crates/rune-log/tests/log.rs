use core::error::Error;
use core::fmt;

use rune_log::{
    Level, LevelFilter, Log, Metadata, MetadataBuilder, Record, RecordBuilder, STATIC_MAX_LEVEL,
    max_level, set_logger, set_max_level,
};

#[cfg(feature = "std")]
use rune_log::{debug, error, info, log, log_enabled, logger, trace, warn};

struct NoopOther;

impl Log for NoopOther {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        false
    }

    fn log(&self, _record: &Record<'_>) {}

    fn flush(&self) {}
}

static OTHER: NoopOther = NoopOther;

#[test]
fn level_and_filter_ordering() {
    assert!(Level::Error < Level::Warn);
    assert!(Level::Warn < Level::Info);
    assert!(Level::Info < Level::Debug);
    assert!(Level::Debug < Level::Trace);
    assert_eq!(Level::max(), Level::Trace);

    assert!(LevelFilter::Off < LevelFilter::Error);
    assert!(LevelFilter::Error < LevelFilter::Warn);
    assert!(LevelFilter::Warn < LevelFilter::Info);
    assert!(LevelFilter::Info < LevelFilter::Debug);
    assert!(LevelFilter::Debug < LevelFilter::Trace);
    assert_eq!(LevelFilter::max(), LevelFilter::Trace);

    assert!(LevelFilter::Off < Level::Error);
    assert!(Level::Error > LevelFilter::Off);
    assert_ne!(Level::Error, LevelFilter::Off);

    for (level, filter) in [
        (Level::Error, LevelFilter::Error),
        (Level::Warn, LevelFilter::Warn),
        (Level::Info, LevelFilter::Info),
        (Level::Debug, LevelFilter::Debug),
        (Level::Trace, LevelFilter::Trace),
    ] {
        assert_eq!(level, filter);
        assert_eq!(filter, level);
        assert!(level <= filter);
        assert!(level >= filter);
        assert!(filter <= level);
        assert!(filter >= level);
        assert_eq!(level.to_level_filter(), filter);
        assert_eq!(LevelFilter::from(level), filter);
        assert_eq!(filter.to_level(), Some(level));
    }
    assert_eq!(LevelFilter::Off.to_level(), None);
}

#[test]
fn level_display_and_parse() {
    for (level, expected) in [
        (Level::Error, "ERROR"),
        (Level::Warn, "WARN"),
        (Level::Info, "INFO"),
        (Level::Debug, "DEBUG"),
        (Level::Trace, "TRACE"),
    ] {
        assert_eq!(level.as_str(), expected);
        assert_eq!(level.to_string(), expected);
        assert_eq!(expected.parse::<Level>().unwrap(), level);
        assert_eq!(expected.to_ascii_lowercase().parse::<Level>().unwrap(), level);
    }
    assert_eq!(format!("{:<5}", Level::Info), "INFO ");

    for (filter, expected) in [
        (LevelFilter::Off, "OFF"),
        (LevelFilter::Error, "ERROR"),
        (LevelFilter::Warn, "WARN"),
        (LevelFilter::Info, "INFO"),
        (LevelFilter::Debug, "DEBUG"),
        (LevelFilter::Trace, "TRACE"),
    ] {
        assert_eq!(filter.as_str(), expected);
        assert_eq!(filter.to_string(), expected);
        assert_eq!(expected.parse::<LevelFilter>().unwrap(), filter);
        assert_eq!(
            expected.to_ascii_lowercase().parse::<LevelFilter>().unwrap(),
            filter
        );
    }

    assert!("off".parse::<Level>().is_err());
    let err = "unknown".parse::<LevelFilter>().unwrap_err();
    let dyn_err: &dyn Error = &err;
    assert!(!dyn_err.to_string().is_empty());
}

#[test]
fn metadata_and_record_builders() {
    let default_meta = MetadataBuilder::default().build();
    assert_eq!(default_meta.level(), Level::Info);
    assert_eq!(default_meta.target(), "");

    let meta = Metadata::builder()
        .level(Level::Error)
        .target("wgpu_hal::dx12")
        .build();
    assert_eq!(meta.level(), Level::Error);
    assert_eq!(meta.target(), "wgpu_hal::dx12");

    let default_rec = RecordBuilder::default().build();
    assert_eq!(default_rec.level(), Level::Info);
    assert_eq!(default_rec.target(), "");
    assert_eq!(default_rec.args().to_string(), "");
    assert_eq!(default_rec.module_path(), None);
    assert_eq!(default_rec.module_path_static(), None);
    assert_eq!(default_rec.file(), None);
    assert_eq!(default_rec.file_static(), None);
    assert_eq!(default_rec.line(), None);

    fn check_borrowed(args: fmt::Arguments<'_>) {
        let target = String::from("custom::target");
        let module = String::from("custom::module");
        let file = String::from("custom.rs");
        let rec = Record::builder()
            .args(args)
            .level(Level::Warn)
            .target(&target)
            .module_path(Some(&module))
            .file(Some(&file))
            .line(Some(42))
            .build();
        assert_eq!(rec.level(), Level::Warn);
        assert_eq!(rec.target(), "custom::target");
        assert_eq!(rec.metadata().level(), Level::Warn);
        assert_eq!(rec.metadata().target(), "custom::target");
        assert_eq!(rec.args().to_string(), "count=7");
        assert_eq!(rec.module_path(), Some("custom::module"));
        assert_eq!(rec.module_path_static(), None);
        assert_eq!(rec.file(), Some("custom.rs"));
        assert_eq!(rec.file_static(), None);
        assert_eq!(rec.line(), Some(42));
    }
    check_borrowed(format_args!("count={}", 7));

    fn check_static(args: fmt::Arguments<'_>) {
        let rec_meta = Metadata::builder()
            .level(Level::Trace)
            .target("meta::target")
            .build();
        let rec = Record::builder()
            .args(args)
            .metadata(rec_meta)
            .module_path_static(Some("static::mod"))
            .file_static(Some("static.rs"))
            .line(Some(99))
            .build();
        assert_eq!(rec.level(), Level::Trace);
        assert_eq!(rec.target(), "meta::target");
        assert_eq!(rec.args().to_string(), "static");
        assert_eq!(rec.module_path(), Some("static::mod"));
        assert_eq!(rec.module_path_static(), Some("static::mod"));
        assert_eq!(rec.file(), Some("static.rs"));
        assert_eq!(rec.file_static(), Some("static.rs"));
        assert_eq!(rec.line(), Some(99));
    }
    check_static(format_args!("static"));
}

#[test]
fn static_max_level_matches_features() {
    let expected = if cfg!(feature = "max_level_off")
        || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_off"))
    {
        LevelFilter::Off
    } else if cfg!(feature = "max_level_error")
        || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_error"))
    {
        LevelFilter::Error
    } else if cfg!(feature = "max_level_warn")
        || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_warn"))
    {
        LevelFilter::Warn
    } else if cfg!(feature = "max_level_info")
        || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_info"))
    {
        LevelFilter::Info
    } else if cfg!(feature = "max_level_debug")
        || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_debug"))
    {
        LevelFilter::Debug
    } else {
        LevelFilter::Trace
    };
    assert_eq!(STATIC_MAX_LEVEL, expected);
}

#[cfg(not(feature = "std"))]
#[test]
fn no_std_rejects_set_logger_and_tracks_max_level() {
    assert_eq!(max_level(), LevelFilter::Off);
    let err = set_logger(&OTHER).unwrap_err();
    let dyn_err: &dyn Error = &err;
    assert!(!dyn_err.to_string().is_empty());
    set_max_level(LevelFilter::Warn);
    assert_eq!(max_level(), LevelFilter::Warn);
    set_max_level(LevelFilter::Off);
}

#[cfg(feature = "std")]
mod global_logger {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Captured {
        level: Level,
        target: String,
        message: String,
        module_path: Option<String>,
        module_path_static: Option<&'static str>,
        file: Option<String>,
        file_static: Option<&'static str>,
        line: Option<u32>,
    }

    struct CaptureLogger {
        entries: Mutex<Vec<Captured>>,
        blocked_target: Mutex<Option<&'static str>>,
        flushes: AtomicUsize,
    }

    impl CaptureLogger {
        const fn new() -> Self {
            Self {
                entries: Mutex::new(Vec::new()),
                blocked_target: Mutex::new(None),
                flushes: AtomicUsize::new(0),
            }
        }

        fn take(&self) -> Vec<Captured> {
            let mut guard = self.entries.lock().unwrap();
            core::mem::take(&mut *guard)
        }

        fn set_blocked_target(&self, target: Option<&'static str>) {
            let mut guard = self.blocked_target.lock().unwrap();
            *guard = target;
        }
    }

    impl Log for CaptureLogger {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            let blocked = *self.blocked_target.lock().unwrap();
            blocked.is_none_or(|b| b != metadata.target())
        }

        fn log(&self, record: &Record<'_>) {
            let entry = Captured {
                level: record.level(),
                target: record.target().to_owned(),
                message: record.args().to_string(),
                module_path: record.module_path().map(str::to_owned),
                module_path_static: record.module_path_static(),
                file: record.file().map(str::to_owned),
                file_static: record.file_static(),
                line: record.line(),
            };
            let mut guard = self.entries.lock().unwrap();
            guard.push(entry);
        }

        fn flush(&self) {
            self.flushes.fetch_add(1, Ordering::Relaxed);
        }
    }

    static CAPTURE: CaptureLogger = CaptureLogger::new();

    #[test]
    fn set_logger_max_level_gating_and_macros() {
        // Default state before installing a logger: Off and backed by NopLogger.
        assert_eq!(max_level(), LevelFilter::Off);
        assert!(!log_enabled!(Level::Error));

        let evals = AtomicUsize::new(0);
        let expensive = || -> usize { evals.fetch_add(1, Ordering::Relaxed) + 1 };
        error!("skipped while off: {}", expensive());
        assert_eq!(evals.load(Ordering::Relaxed), 0);

        set_max_level(LevelFilter::Trace);
        assert!(!log_enabled!(Level::Error));
        error!("dropped by nop logger");
        set_max_level(LevelFilter::Off);

        // First set_logger succeeds; subsequent calls return SetLoggerError.
        assert_eq!(set_logger(&CAPTURE), Ok(()));
        let err = set_logger(&OTHER).unwrap_err();
        let dyn_err: &dyn Error = &err;
        assert!(!dyn_err.to_string().is_empty());

        logger().flush();
        assert_eq!(CAPTURE.flushes.load(Ordering::Relaxed), 1);

        if STATIC_MAX_LEVEL != LevelFilter::Trace {
            return;
        }

        // Disabled levels never evaluate formatting arguments or target expressions.
        set_max_level(LevelFilter::Info);
        assert_eq!(max_level(), LevelFilter::Info);
        debug!("not evaluated: {}", expensive());
        trace!("not evaluated: {}", expensive());
        log!(Level::Debug, "not evaluated: {}", expensive());
        log!(
            target: {
                let _ = expensive();
                "lazy_target"
            },
            Level::Trace,
            "not evaluated"
        );
        assert_eq!(evals.load(Ordering::Relaxed), 0);
        assert!(CAPTURE.take().is_empty());

        // Enabled level evaluates arguments once and records exact fields.
        set_max_level(LevelFilter::Debug);
        assert!(log_enabled!(Level::Error));
        assert!(log_enabled!(Level::Debug));
        assert!(!log_enabled!(Level::Trace));
        let expected_line = line!() + 1;
        debug!("evaluated={}", expensive());
        trace!("still skipped={}", expensive());
        assert_eq!(evals.load(Ordering::Relaxed), 1);

        let entries = CAPTURE.take();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].level, Level::Debug);
        assert_eq!(entries[0].target, module_path!());
        assert_eq!(entries[0].message, "evaluated=1");
        assert_eq!(entries[0].module_path.as_deref(), Some(module_path!()));
        assert_eq!(entries[0].module_path_static, Some(module_path!()));
        assert_eq!(entries[0].file.as_deref(), Some(file!()));
        assert_eq!(entries[0].file_static, Some(file!()));
        assert_eq!(entries[0].line, Some(expected_line));

        // Macro hygiene: caller local named `lvl` is preserved inside inline format capture.
        let lvl = 123;
        info!("lvl={lvl}");
        assert_eq!(CAPTURE.take()[0].message, "lvl=123");

        // All five shorthand macros plus `log!`, with and without `target:`.
        set_max_level(LevelFilter::Trace);
        let dyn_target = String::from("dyn::target");
        error!(target: "t::err", "e");
        warn!(target: "t::warn", "w {}", 1,);
        info!(target: &dyn_target, "i");
        debug!("d");
        trace!("t");
        for (level, label) in [
            (Level::Error, "le"),
            (Level::Warn, "lw"),
            (Level::Info, "li"),
            (Level::Debug, "ld"),
            (Level::Trace, "lt"),
        ] {
            log!(target: "t::dyn", level, "{label}");
        }
        let entries = CAPTURE.take();
        let summary: Vec<(Level, &str, &str)> = entries
            .iter()
            .map(|e| (e.level, e.target.as_str(), e.message.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (Level::Error, "t::err", "e"),
                (Level::Warn, "t::warn", "w 1"),
                (Level::Info, "dyn::target", "i"),
                (Level::Debug, module_path!(), "d"),
                (Level::Trace, module_path!(), "t"),
                (Level::Error, "t::dyn", "le"),
                (Level::Warn, "t::dyn", "lw"),
                (Level::Info, "t::dyn", "li"),
                (Level::Debug, "t::dyn", "ld"),
                (Level::Trace, "t::dyn", "lt"),
            ]
        );

        // Logger::enabled target filtering gates both `log_enabled!` and `log!`.
        CAPTURE.set_blocked_target(Some("muted"));
        assert!(!log_enabled!(target: "muted", Level::Error));
        assert!(log_enabled!(target: "allowed", Level::Trace));
        error!(target: "muted", "suppressed");
        error!(target: "allowed", "kept");
        let entries = CAPTURE.take();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].target, "allowed");
        assert_eq!(entries[0].message, "kept");
        CAPTURE.set_blocked_target(None);

        set_max_level(LevelFilter::Off);
    }
}
