//! Pure-Rust D3D11 event-query (`D3D11_QUERY_EVENT`) completion classification.
//!
//! Kept free of Windows FFI types so non-Windows `cargo test -p rune-win-com` runs execute its
//! unit tests alongside the Windows COM vtable and WARP tests.

#[cfg(test)]
#[path = "event_query_tests.rs"]
mod tests;

/// Completion state of a single `D3D11_QUERY_EVENT` poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum D3d11EventQueryStatus {
    /// GPU work up to `End(query)` is not confirmed complete yet
    /// (`GetData` returned `S_FALSE`, or `S_OK` with a zero `BOOL`).
    Pending,
    /// GPU work up to `End(query)` has completed (`GetData` returned `S_OK` with a non-zero
    /// `BOOL`).
    Completed,
}

/// Classifies a raw `(hresult, done_bool)` result from `ID3D11DeviceContext::GetData` for a
/// `D3D11_QUERY_EVENT` query.
///
/// - Any failed `HRESULT` (`hr < 0`) returns `Err(hr)`.
/// - `S_OK` (`0`) with a non-zero `BOOL` returns `Ok(D3d11EventQueryStatus::Completed)`.
/// - `S_FALSE` (`1`), `S_OK` with `BOOL(0)`, or any other non-error non-`S_OK` status returns
///   `Ok(D3d11EventQueryStatus::Pending)` so a caller never releases a source texture before
///   completion is certain.
#[inline]
pub const fn classify_event_query_getdata(
    hr: i32,
    done: i32,
) -> Result<D3d11EventQueryStatus, i32> {
    if hr < 0 {
        Err(hr)
    } else if hr == 0 && done != 0 {
        Ok(D3d11EventQueryStatus::Completed)
    } else {
        Ok(D3d11EventQueryStatus::Pending)
    }
}
