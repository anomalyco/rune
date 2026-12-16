//! Declarative [`json!`](crate::json) macro for constructing [`Value`](crate::Value)
//! literals without external dependencies or `std`.

/// Internal implementation detail of [`json!`](crate::json).
#[doc(hidden)]
#[macro_export]
macro_rules! json_internal {
    //////////////////////////////////////////////////////////////////////////
    // Array accumulator: collects elements and wraps them via `Value::Array`.
    //////////////////////////////////////////////////////////////////////////

    (@array [$($elems:expr,)*]) => {
        $crate::__private::array([$($elems,)*])
    };
    (@array [$($elems:expr,)*] null) => {
        $crate::__private::array([$($elems,)* $crate::Value::Null])
    };
    (@array [$($elems:expr,)*] null, $($rest:tt)*) => {
        $crate::json_internal!(@array [$($elems,)* $crate::Value::Null,] $($rest)*)
    };
    (@array [$($elems:expr,)*] true) => {
        $crate::__private::array([$($elems,)* $crate::Value::Bool(true)])
    };
    (@array [$($elems:expr,)*] true, $($rest:tt)*) => {
        $crate::json_internal!(@array [$($elems,)* $crate::Value::Bool(true),] $($rest)*)
    };
    (@array [$($elems:expr,)*] false) => {
        $crate::__private::array([$($elems,)* $crate::Value::Bool(false)])
    };
    (@array [$($elems:expr,)*] false, $($rest:tt)*) => {
        $crate::json_internal!(@array [$($elems,)* $crate::Value::Bool(false),] $($rest)*)
    };
    (@array [$($elems:expr,)*] [$($array:tt)*]) => {
        $crate::__private::array([$($elems,)* $crate::json_internal!([$($array)*])])
    };
    (@array [$($elems:expr,)*] [$($array:tt)*], $($rest:tt)*) => {
        $crate::json_internal!(
            @array [$($elems,)* $crate::json_internal!([$($array)*]),] $($rest)*
        )
    };
    (@array [$($elems:expr,)*] {$($map:tt)*}) => {
        $crate::__private::array([$($elems,)* $crate::json_internal!({$($map)*})])
    };
    (@array [$($elems:expr,)*] {$($map:tt)*}, $($rest:tt)*) => {
        $crate::json_internal!(
            @array [$($elems,)* $crate::json_internal!({$($map)*}),] $($rest)*
        )
    };
    (@array [$($elems:expr,)*] $next:expr, $($rest:tt)*) => {
        $crate::json_internal!(@array [$($elems,)* $crate::__private::value($next),] $($rest)*)
    };
    (@array [$($elems:expr,)*] $last:expr) => {
        $crate::__private::array([$($elems,)* $crate::__private::value($last)])
    };

    //////////////////////////////////////////////////////////////////////////
    // Object accumulator: `@object [entries...] (key_tt...) (rest_tt...)`.
    // Preserves member insertion order and `::` paths inside key expressions.
    //////////////////////////////////////////////////////////////////////////

    (@object [$($entries:expr,)*] () ()) => {
        $crate::__private::object([$($entries,)*])
    };
    (@object [$($entries:expr,)*] ($($key:tt)*) (:: $($rest:tt)+)) => {
        $crate::json_internal!(@object [$($entries,)*] ($($key)* ::) ($($rest)+))
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: null)) => {
        $crate::__private::object([
            $($entries,)*
            ($crate::__private::key($($key)+), $crate::Value::Null),
        ])
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: null, $($rest:tt)*)) => {
        $crate::json_internal!(
            @object [$($entries,)* ($crate::__private::key($($key)+), $crate::Value::Null),]
            () ($($rest)*)
        )
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: true)) => {
        $crate::__private::object([
            $($entries,)*
            ($crate::__private::key($($key)+), $crate::Value::Bool(true)),
        ])
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: true, $($rest:tt)*)) => {
        $crate::json_internal!(
            @object [$($entries,)* ($crate::__private::key($($key)+), $crate::Value::Bool(true)),]
            () ($($rest)*)
        )
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: false)) => {
        $crate::__private::object([
            $($entries,)*
            ($crate::__private::key($($key)+), $crate::Value::Bool(false)),
        ])
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: false, $($rest:tt)*)) => {
        $crate::json_internal!(
            @object [$($entries,)* ($crate::__private::key($($key)+), $crate::Value::Bool(false)),]
            () ($($rest)*)
        )
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: [$($array:tt)*])) => {
        $crate::__private::object([
            $($entries,)*
            ($crate::__private::key($($key)+), $crate::json_internal!([$($array)*])),
        ])
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: [$($array:tt)*], $($rest:tt)*)) => {
        $crate::json_internal!(
            @object [
                $($entries,)*
                ($crate::__private::key($($key)+), $crate::json_internal!([$($array)*])),
            ]
            () ($($rest)*)
        )
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: {$($map:tt)*})) => {
        $crate::__private::object([
            $($entries,)*
            ($crate::__private::key($($key)+), $crate::json_internal!({$($map)*})),
        ])
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: {$($map:tt)*}, $($rest:tt)*)) => {
        $crate::json_internal!(
            @object [
                $($entries,)*
                ($crate::__private::key($($key)+), $crate::json_internal!({$($map)*})),
            ]
            () ($($rest)*)
        )
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: $value:expr, $($rest:tt)*)) => {
        $crate::json_internal!(
            @object [
                $($entries,)*
                ($crate::__private::key($($key)+), $crate::__private::value($value)),
            ]
            () ($($rest)*)
        )
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: $value:expr)) => {
        $crate::__private::object([
            $($entries,)*
            ($crate::__private::key($($key)+), $crate::__private::value($value)),
        ])
    };
    (@object [$($entries:expr,)*] () (: $($rest:tt)*)) => {
        ::core::compile_error!("expected object key before `:` in json! macro")
    };
    (@object [$($entries:expr,)*] ($($key:tt)*) (, $($rest:tt)*)) => {
        ::core::compile_error!("unexpected `,` in json! object key")
    };
    (@object [$($entries:expr,)*] ($($key:tt)+) (: $($rest:tt)*)) => {
        ::core::compile_error!("invalid object value in json! macro")
    };
    (@object [$($entries:expr,)*] ($($key:tt)*) ($tt:tt $($rest:tt)*)) => {
        $crate::json_internal!(@object [$($entries,)*] ($($key)* $tt) ($($rest)*))
    };

    //////////////////////////////////////////////////////////////////////////
    // Entry points.
    //////////////////////////////////////////////////////////////////////////

    (null) => {
        $crate::Value::Null
    };
    (true) => {
        $crate::Value::Bool(true)
    };
    (false) => {
        $crate::Value::Bool(false)
    };
    ([]) => {
        $crate::__private::array([])
    };
    ([$($tt:tt)+]) => {
        $crate::json_internal!(@array [] $($tt)+)
    };
    ({}) => {
        $crate::__private::object([])
    };
    ({$($tt:tt)+}) => {
        $crate::json_internal!(@object [] () ($($tt)+))
    };
    ($other:expr) => {
        $crate::__private::value($other)
    };
}

/// Constructs an owned [`Value`](crate::Value) from a JSON literal.
///
/// Supports `null`, booleans, arrays, objects (preserving member insertion
/// order), trailing commas, and arbitrary Rust expressions for object keys
/// (via `Into<String>`) and values (via `Into<Value>`). Works in `#![no_std]`
/// crates without importing `alloc`.
///
/// ```
/// use rune_json::{Value, json};
///
/// let value = json!({
///     "name": "rune",
///     "ok": true,
///     "items": [1, null, "two"],
/// });
/// assert_eq!(value["name"], Value::from("rune"));
/// assert_eq!(value["items"][0], Value::Int(1));
/// assert!(value["missing"].is_null());
/// ```
#[macro_export]
macro_rules! json {
    ($($json:tt)+) => {
        $crate::json_internal!($($json)+)
    };
}
