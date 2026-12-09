//! Process environment access. Returns `None`/`false` on browser `wasm32`
//! (`wasm32-unknown-unknown`), where there is no process environment, and keeps `std::env`
//! lookups in one place (including WASI).

/// Reads the UTF-8 environment variable `name`, or `None` if unset, non-UTF-8, or in a browser.
pub fn var(name: &str) -> Option<String> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = name;
        None
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        #[allow(clippy::disallowed_methods)]
        std::env::var(name).ok()
    }
}

/// Reads the OS-string environment variable `name`, or `None` if unset or in a browser.
pub fn var_os(name: &str) -> Option<std::ffi::OsString> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = name;
        None
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        std::env::var_os(name)
    }
}

/// Returns `true` when `name` is set to `"1"`, `"true"`, `"TRUE"`, or `"yes"`.
pub fn flag(name: &str) -> bool {
    matches!(var(name).as_deref(), Some("1" | "true" | "TRUE" | "yes"))
}
