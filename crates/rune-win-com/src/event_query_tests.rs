use super::{D3d11EventQueryStatus, classify_event_query_getdata};

const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_FAIL: i32 = 0x8000_4005_u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005_u32 as i32;
const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007_u32 as i32;

#[test]
fn event_query_completed_requires_s_ok_and_nonzero_bool() {
    assert_eq!(classify_event_query_getdata(S_OK, 1), Ok(D3d11EventQueryStatus::Completed));
    assert_eq!(classify_event_query_getdata(S_OK, -1), Ok(D3d11EventQueryStatus::Completed));
    assert_eq!(classify_event_query_getdata(S_OK, 0), Ok(D3d11EventQueryStatus::Pending));
}

#[test]
fn event_query_s_false_stays_pending_even_with_stale_nonzero_bool() {
    assert_eq!(classify_event_query_getdata(S_FALSE, 0), Ok(D3d11EventQueryStatus::Pending));
    assert_eq!(classify_event_query_getdata(S_FALSE, 1), Ok(D3d11EventQueryStatus::Pending));
    // Unexpected non-error non-S_OK HRESULT must also never be mistaken for completion.
    assert_eq!(classify_event_query_getdata(2, 1), Ok(D3d11EventQueryStatus::Pending));
}

#[test]
fn event_query_negative_hresult_reports_device_error() {
    for err in [E_FAIL, E_INVALIDARG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET] {
        assert_eq!(classify_event_query_getdata(err, 0), Err(err));
        assert_eq!(classify_event_query_getdata(err, 1), Err(err));
    }
}
