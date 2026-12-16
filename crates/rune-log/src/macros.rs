/// Logs a message at the specified [`Level`](crate::Level).
///
/// Accepts an optional `target: <expr>,` prefix before the level expression; otherwise the
/// calling module's path is used as the target. Neither `$target` nor the formatting arguments
/// are evaluated when the message is filtered out by
/// [`STATIC_MAX_LEVEL`](crate::STATIC_MAX_LEVEL) or [`max_level`](crate::max_level).
#[macro_export]
macro_rules! log {
    (target: $target:expr, $lvl:expr, $($arg:tt)+) => {{
        let lvl: $crate::Level = $lvl;
        if $crate::__private_api::static_enabled(lvl) && lvl <= $crate::max_level() {
            const __RUNE_LOG_LOC: $crate::__private_api::Location =
                $crate::__private_api::Location {
                    module_path: ::core::module_path!(),
                    file: ::core::file!(),
                    line: ::core::line!(),
                };
            $crate::__private_api::log(
                ::core::format_args!($($arg)+),
                lvl,
                $target,
                &__RUNE_LOG_LOC,
            );
        }
    }};
    ($lvl:expr, $($arg:tt)+) => {
        $crate::log!(target: ::core::module_path!(), $lvl, $($arg)+)
    };
}

/// Logs a message at [`Level::Error`](crate::Level::Error).
#[macro_export]
macro_rules! error {
    (target: $target:expr, $($arg:tt)+) => {
        $crate::log!(target: $target, $crate::Level::Error, $($arg)+)
    };
    ($($arg:tt)+) => {
        $crate::log!($crate::Level::Error, $($arg)+)
    };
}

/// Logs a message at [`Level::Warn`](crate::Level::Warn).
#[macro_export]
macro_rules! warn {
    (target: $target:expr, $($arg:tt)+) => {
        $crate::log!(target: $target, $crate::Level::Warn, $($arg)+)
    };
    ($($arg:tt)+) => {
        $crate::log!($crate::Level::Warn, $($arg)+)
    };
}

/// Logs a message at [`Level::Info`](crate::Level::Info).
#[macro_export]
macro_rules! info {
    (target: $target:expr, $($arg:tt)+) => {
        $crate::log!(target: $target, $crate::Level::Info, $($arg)+)
    };
    ($($arg:tt)+) => {
        $crate::log!($crate::Level::Info, $($arg)+)
    };
}

/// Logs a message at [`Level::Debug`](crate::Level::Debug).
#[macro_export]
macro_rules! debug {
    (target: $target:expr, $($arg:tt)+) => {
        $crate::log!(target: $target, $crate::Level::Debug, $($arg)+)
    };
    ($($arg:tt)+) => {
        $crate::log!($crate::Level::Debug, $($arg)+)
    };
}

/// Logs a message at [`Level::Trace`](crate::Level::Trace).
#[macro_export]
macro_rules! trace {
    (target: $target:expr, $($arg:tt)+) => {
        $crate::log!(target: $target, $crate::Level::Trace, $($arg)+)
    };
    ($($arg:tt)+) => {
        $crate::log!($crate::Level::Trace, $($arg)+)
    };
}

/// Determines whether a message logged at the specified [`Level`](crate::Level) would be enabled.
///
/// Accepts an optional `target: <expr>,` prefix; otherwise defaults to the calling module path.
#[macro_export]
macro_rules! log_enabled {
    (target: $target:expr, $lvl:expr $(,)?) => {{
        let lvl: $crate::Level = $lvl;
        $crate::__private_api::static_enabled(lvl)
            && lvl <= $crate::max_level()
            && $crate::__private_api::enabled(lvl, $target)
    }};
    ($lvl:expr $(,)?) => {
        $crate::log_enabled!(target: ::core::module_path!(), $lvl)
    };
}
