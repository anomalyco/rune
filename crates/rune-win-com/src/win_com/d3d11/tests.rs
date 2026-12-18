#![allow(unsafe_code, clippy::undocumented_unsafe_blocks)]

use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};
use core::ptr;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_win32::core::BOOL;

use super::*;
use crate::win_com::dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_FORMAT_B8G8R8A8_UNORM};
use crate::win_com::{
    ComInterface, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0, Guid,
    HResult, IUnknownVtbl,
};

#[test]
fn event_query_abi_iids_and_desc_layout() {
    assert_eq!(
        ID3D11Asynchronous::IID,
        Guid::from_u128(0x4b35d0cd_1e15_4258_9c98_1b1333f6dd3b)
    );
    assert_eq!(ID3D11Query::IID, Guid::from_u128(0xd6c00747_87b7_425e_b84d_44d108560afd));
    assert_eq!(D3D11_QUERY_EVENT, D3D11_QUERY(0));
    assert_eq!(D3D11_QUERY_MISC_PREDICATEHINT, D3D11_QUERY_MISC_FLAG(1));
    assert_eq!(D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_ASYNC_GETDATA_FLAG(1));
    assert_eq!(
        D3D11_QUERY_DESC::default(),
        D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }
    );
    assert_eq!(size_of::<D3D11_QUERY_DESC>(), 8);
    assert_eq!(align_of::<D3D11_QUERY_DESC>(), 4);
    assert_eq!(offset_of!(D3D11_QUERY_DESC, Query), 0);
    assert_eq!(offset_of!(D3D11_QUERY_DESC, MiscFlags), 4);
}

// ── Mock COM harness for deterministic lifecycle, S_FALSE, timeout & device-error coverage ────

#[derive(Clone, Copy, Debug)]
struct MockGetDataReply {
    hr: HResult,
    write_bool: Option<BOOL>,
}

#[derive(Default)]
struct MockCounters {
    device_drops: AtomicUsize,
    query_drops: AtomicUsize,
    context_drops: AtomicUsize,
}

#[derive(Default)]
struct MockContextLog {
    begin_ptrs: Vec<usize>,
    end_ptrs: Vec<usize>,
    getdata_flags: Vec<u32>,
    getdata_sizes: Vec<u32>,
    replies: VecDeque<MockGetDataReply>,
    signal_calls: Vec<(usize, u64)>,
}

#[repr(C)]
struct MockDevice {
    vtbl: *const ID3D11DeviceVtbl,
    refs: AtomicU32,
    counters: Arc<MockCounters>,
    fail_create_query: Option<HResult>,
}

#[repr(C)]
struct MockQuery {
    vtbl: *const ID3D11QueryVtbl,
    refs: AtomicU32,
    counters: Arc<MockCounters>,
    desc: D3D11_QUERY_DESC,
    device: *mut MockDevice,
}

#[repr(C)]
struct MockContext {
    vtbl: *const ID3D11DeviceContext4Vtbl,
    refs: AtomicU32,
    counters: Arc<MockCounters>,
    device: *mut MockDevice,
    log: Arc<Mutex<MockContextLog>>,
}

unsafe extern "system" fn mock_device_qi(
    this: *mut c_void,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() {
        return HResult::E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == ID3D11Device::IID {
        unsafe { mock_device_addref(this) };
        unsafe { *out = this };
        HResult::S_OK
    } else {
        unsafe { *out = ptr::null_mut() };
        HResult::E_NOINTERFACE
    }
}

unsafe extern "system" fn mock_device_addref(this: *mut c_void) -> u32 {
    let dev = unsafe { &*this.cast::<MockDevice>() };
    dev.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn mock_device_release(this: *mut c_void) -> u32 {
    let dev = unsafe { &*this.cast::<MockDevice>() };
    let prev = dev.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        let boxed = unsafe { Box::from_raw(this.cast::<MockDevice>()) };
        boxed.counters.device_drops.fetch_add(1, Ordering::SeqCst);
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn stub_create_tex2d(
    _: *mut c_void,
    _: *const D3D11_TEXTURE2D_DESC,
    _: *const D3D11_SUBRESOURCE_DATA,
    _: *mut *mut c_void,
) -> HResult {
    HResult::E_NOTIMPL
}

unsafe extern "system" fn stub_create_rtv(
    _: *mut c_void,
    _: *mut c_void,
    _: *const c_void,
    _: *mut *mut c_void,
) -> HResult {
    HResult::E_NOTIMPL
}

unsafe extern "system" fn mock_device_create_query(
    this: *mut c_void,
    desc: *const D3D11_QUERY_DESC,
    out: *mut *mut c_void,
) -> HResult {
    let dev_ptr = this.cast::<MockDevice>();
    let dev = unsafe { &*dev_ptr };
    if let Some(err) = dev.fail_create_query {
        return err;
    }
    if desc.is_null() {
        return HResult::E_INVALIDARG;
    }
    if out.is_null() {
        // Matches D3D11 validation mode: NULL ppQuery returns S_FALSE when desc is valid.
        return HResult::S_FALSE;
    }
    unsafe { mock_device_addref(this) };
    let q = Box::new(MockQuery {
        vtbl: &raw const MOCK_QUERY_VTBL,
        refs: AtomicU32::new(1),
        counters: dev.counters.clone(),
        desc: unsafe { *desc },
        device: dev_ptr,
    });
    unsafe { *out = Box::into_raw(q).cast() };
    HResult::S_OK
}

unsafe extern "system" fn stub_device_removed_reason(_: *mut c_void) -> HResult {
    HResult::S_OK
}

static MOCK_DEVICE_VTBL: ID3D11DeviceVtbl = ID3D11DeviceVtbl {
    base: IUnknownVtbl {
        QueryInterface: mock_device_qi,
        AddRef: mock_device_addref,
        Release: mock_device_release,
    },
    _pad_3_4: [0; 2],
    CreateTexture2D: stub_create_tex2d,
    _pad_6_8: [0; 3],
    CreateRenderTargetView: stub_create_rtv,
    _pad_10_23: [0; 14],
    CreateQuery: mock_device_create_query,
    _pad_25_38: [0; 14],
    GetDeviceRemovedReason: stub_device_removed_reason,
    _pad_40_42: [0; 3],
};

unsafe extern "system" fn mock_query_qi(
    this: *mut c_void,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() {
        return HResult::E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == ID3D11Query::IID || iid == ID3D11Asynchronous::IID || iid == ID3D11DeviceChild::IID {
        unsafe { mock_query_addref(this) };
        unsafe { *out = this };
        HResult::S_OK
    } else {
        unsafe { *out = ptr::null_mut() };
        HResult::E_NOINTERFACE
    }
}

unsafe extern "system" fn mock_query_addref(this: *mut c_void) -> u32 {
    let q = unsafe { &*this.cast::<MockQuery>() };
    q.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn mock_query_release(this: *mut c_void) -> u32 {
    let q = unsafe { &*this.cast::<MockQuery>() };
    let prev = q.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        let boxed = unsafe { Box::from_raw(this.cast::<MockQuery>()) };
        unsafe { mock_device_release(boxed.device.cast()) };
        boxed.counters.query_drops.fetch_add(1, Ordering::SeqCst);
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn mock_query_get_device(this: *mut c_void, out: *mut *mut c_void) {
    let q = unsafe { &*this.cast::<MockQuery>() };
    unsafe { mock_device_addref(q.device.cast()) };
    unsafe { *out = q.device.cast() };
}

unsafe extern "system" fn mock_query_get_data_size(this: *mut c_void) -> u32 {
    let q = unsafe { &*this.cast::<MockQuery>() };
    if q.desc.Query == D3D11_QUERY_EVENT { size_of::<BOOL>() as u32 } else { 0 }
}

unsafe extern "system" fn mock_query_get_desc(this: *mut c_void, desc: *mut D3D11_QUERY_DESC) {
    let q = unsafe { &*this.cast::<MockQuery>() };
    unsafe { *desc = q.desc };
}

static MOCK_QUERY_VTBL: ID3D11QueryVtbl = ID3D11QueryVtbl {
    base: ID3D11AsynchronousVtbl {
        base: ID3D11DeviceChildVtbl {
            base: IUnknownVtbl {
                QueryInterface: mock_query_qi,
                AddRef: mock_query_addref,
                Release: mock_query_release,
            },
            GetDevice: mock_query_get_device,
            _pad_4_6: [0; 3],
        },
        GetDataSize: mock_query_get_data_size,
    },
    GetDesc: mock_query_get_desc,
};

unsafe extern "system" fn mock_ctx_qi(
    this: *mut c_void,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() {
        return HResult::E_POINTER;
    }
    let iid = unsafe { *riid };
    if iid == ID3D11DeviceContext::IID || iid == ID3D11DeviceContext4::IID {
        unsafe { mock_ctx_addref(this) };
        unsafe { *out = this };
        HResult::S_OK
    } else {
        unsafe { *out = ptr::null_mut() };
        HResult::E_NOINTERFACE
    }
}

unsafe extern "system" fn mock_ctx_addref(this: *mut c_void) -> u32 {
    let ctx = unsafe { &*this.cast::<MockContext>() };
    ctx.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn mock_ctx_release(this: *mut c_void) -> u32 {
    let ctx = unsafe { &*this.cast::<MockContext>() };
    let prev = ctx.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        let boxed = unsafe { Box::from_raw(this.cast::<MockContext>()) };
        unsafe { mock_device_release(boxed.device.cast()) };
        boxed.counters.context_drops.fetch_add(1, Ordering::SeqCst);
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn mock_ctx_get_device(this: *mut c_void, out: *mut *mut c_void) {
    let ctx = unsafe { &*this.cast::<MockContext>() };
    unsafe { mock_device_addref(ctx.device.cast()) };
    unsafe { *out = ctx.device.cast() };
}

unsafe extern "system" fn stub_map(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    _: D3D11_MAP,
    _: u32,
    _: *mut D3D11_MAPPED_SUBRESOURCE,
) -> HResult {
    HResult::E_NOTIMPL
}

unsafe extern "system" fn stub_unmap(_: *mut c_void, _: *mut c_void, _: u32) {}

unsafe extern "system" fn mock_ctx_begin(this: *mut c_void, async_obj: *mut c_void) {
    let ctx = unsafe { &*this.cast::<MockContext>() };
    ctx.log.lock().unwrap().begin_ptrs.push(async_obj.addr());
}

unsafe extern "system" fn mock_ctx_end(this: *mut c_void, async_obj: *mut c_void) {
    let ctx = unsafe { &*this.cast::<MockContext>() };
    ctx.log.lock().unwrap().end_ptrs.push(async_obj.addr());
}

unsafe extern "system" fn mock_ctx_get_data(
    this: *mut c_void,
    _async_obj: *mut c_void,
    data: *mut c_void,
    data_size: u32,
    flags: u32,
) -> HResult {
    let ctx = unsafe { &*this.cast::<MockContext>() };
    let mut log = ctx.log.lock().unwrap();
    log.getdata_flags.push(flags);
    log.getdata_sizes.push(data_size);
    let reply = log
        .replies
        .pop_front()
        .unwrap_or(MockGetDataReply { hr: HResult::S_FALSE, write_bool: None });
    if let Some(val) = reply.write_bool
        && !data.is_null()
        && data_size as usize >= size_of::<BOOL>()
    {
        unsafe { data.cast::<BOOL>().write(val) };
    }
    reply.hr
}

unsafe extern "system" fn stub_copy_subresource(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    _: u32,
    _: u32,
    _: u32,
    _: *mut c_void,
    _: u32,
    _: *const D3D11_BOX,
) {
}

unsafe extern "system" fn stub_copy_resource(_: *mut c_void, _: *mut c_void, _: *mut c_void) {}

unsafe extern "system" fn stub_update_subresource(
    _: *mut c_void,
    _: *mut c_void,
    _: u32,
    _: *const D3D11_BOX,
    _: *const c_void,
    _: u32,
    _: u32,
) {
}

unsafe extern "system" fn stub_clear_rtv(_: *mut c_void, _: *mut c_void, _: *const f32) {}
unsafe extern "system" fn stub_clear_state(_: *mut c_void) {}
unsafe extern "system" fn stub_flush(_: *mut c_void) {}

unsafe extern "system" fn mock_ctx_signal(
    this: *mut c_void,
    fence: *mut c_void,
    value: u64,
) -> HResult {
    let ctx = unsafe { &*this.cast::<MockContext>() };
    ctx.log.lock().unwrap().signal_calls.push((fence.addr(), value));
    HResult::S_OK
}

unsafe extern "system" fn stub_wait(_: *mut c_void, _: *mut c_void, _: u64) -> HResult {
    HResult::S_OK
}

static MOCK_CONTEXT4_VTBL: ID3D11DeviceContext4Vtbl = ID3D11DeviceContext4Vtbl {
    base: ID3D11DeviceContext3Vtbl {
        base: ID3D11DeviceContext2Vtbl {
            base: ID3D11DeviceContext1Vtbl {
                base: ID3D11DeviceContextVtbl {
                    base: ID3D11DeviceChildVtbl {
                        base: IUnknownVtbl {
                            QueryInterface: mock_ctx_qi,
                            AddRef: mock_ctx_addref,
                            Release: mock_ctx_release,
                        },
                        GetDevice: mock_ctx_get_device,
                        _pad_4_6: [0; 3],
                    },
                    _pad_7_13: [0; 7],
                    Map: stub_map,
                    Unmap: stub_unmap,
                    _pad_16_26: [0; 11],
                    Begin: mock_ctx_begin,
                    End: mock_ctx_end,
                    GetData: mock_ctx_get_data,
                    _pad_30_45: [0; 16],
                    CopySubresourceRegion: stub_copy_subresource,
                    CopyResource: stub_copy_resource,
                    UpdateSubresource: stub_update_subresource,
                    _pad_49: 0,
                    ClearRenderTargetView: stub_clear_rtv,
                    _pad_51_109: [0; 59],
                    ClearState: stub_clear_state,
                    Flush: stub_flush,
                    _pad_112_114: [0; 3],
                },
                _pad_115_133: [0; 19],
            },
            _pad_134_143: [0; 10],
        },
        _pad_144_146: [0; 3],
    },
    Signal: mock_ctx_signal,
    Wait: stub_wait,
};

fn make_mock_device_and_context(
    fail_create_query: Option<HResult>,
) -> (ID3D11Device, ID3D11DeviceContext, Arc<MockCounters>, Arc<Mutex<MockContextLog>>) {
    let counters = Arc::new(MockCounters::default());
    let log = Arc::new(Mutex::new(MockContextLog::default()));
    let dev_ptr = Box::into_raw(Box::new(MockDevice {
        vtbl: &raw const MOCK_DEVICE_VTBL,
        refs: AtomicU32::new(2), // 1 for ID3D11Device + 1 held by MockContext
        counters: counters.clone(),
        fail_create_query,
    }));
    let ctx_ptr = Box::into_raw(Box::new(MockContext {
        vtbl: &raw const MOCK_CONTEXT4_VTBL,
        refs: AtomicU32::new(1),
        counters: counters.clone(),
        device: dev_ptr,
        log: log.clone(),
    }));
    let dev = unsafe { ID3D11Device::from_raw(dev_ptr.cast()) };
    let ctx = unsafe { ID3D11DeviceContext::from_raw(ctx_ptr.cast()) };
    (dev, ctx, counters, log)
}

#[test]
fn mock_event_query_lifecycle_pending_completed_timeout_and_error() {
    let (dev, ctx, counters, log) = make_mock_device_and_context(None);
    let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };

    // Validation mode (out = None) succeeds without allocating a query.
    unsafe { dev.CreateQuery(&desc, None) }.expect("CreateQuery validation mode");

    let mut query: Option<ID3D11Query> = None;
    unsafe { dev.CreateQuery(&desc, Some(&mut query)) }.expect("CreateQuery");
    let query = query.expect("non-null query");

    let mut roundtrip = D3D11_QUERY_DESC { Query: D3D11_QUERY(99), MiscFlags: 99 };
    unsafe { query.GetDesc(&mut roundtrip) };
    assert_eq!(roundtrip, desc);
    assert_eq!(unsafe { query.GetDataSize() }, size_of::<BOOL>() as u32);
    assert_eq!(unsafe { query.GetDevice() }.unwrap().as_raw(), dev.as_raw());

    let async_obj: ID3D11Asynchronous = query.cast().expect("cast ID3D11Query -> ID3D11Asynchronous");
    assert_eq!(unsafe { async_obj.GetDataSize() }, size_of::<BOOL>() as u32);
    assert_eq!(unsafe { async_obj.GetDevice() }.unwrap().as_raw(), dev.as_raw());

    // Begin / End record the query pointer and preserve caller control of flushing.
    unsafe {
        ctx.Begin(&async_obj);
        ctx.End(&query);
    }
    {
        let mut l = log.lock().unwrap();
        assert_eq!(l.begin_ptrs, vec![query.as_raw().addr()]);
        assert_eq!(l.end_ptrs, vec![query.as_raw().addr()]);
        // Sequence:
        // 1. S_FALSE -> pending (must NOT release frame)
        // 2. S_OK + BOOL(0) -> pending (must NOT release frame)
        // 3. S_OK + BOOL(1) -> completed (safe to release frame)
        // 4. Raw GetData S_FALSE -> preserved as HResult::S_FALSE
        // 5. Device removed -> Err(DXGI_ERROR_DEVICE_REMOVED)
        // 6. Timeout loop: three S_FALSE replies
        l.replies.extend([
            MockGetDataReply { hr: HResult::S_FALSE, write_bool: Some(1) },
            MockGetDataReply { hr: HResult::S_OK, write_bool: Some(0) },
            MockGetDataReply { hr: HResult::S_OK, write_bool: Some(1) },
            MockGetDataReply { hr: HResult::S_FALSE, write_bool: None },
            MockGetDataReply { hr: DXGI_ERROR_DEVICE_REMOVED, write_bool: Some(1) },
            MockGetDataReply { hr: HResult::S_FALSE, write_bool: None },
            MockGetDataReply { hr: HResult::S_FALSE, write_bool: None },
            MockGetDataReply { hr: HResult::S_FALSE, write_bool: None },
        ]);
    }

    let mut source_frame_held = true;
    assert_eq!(
        unsafe { ctx.poll_event_query(&query, D3D11_ASYNC_GETDATA_DONOTFLUSH.0) },
        Ok(D3d11EventQueryStatus::Pending)
    );
    assert!(source_frame_held, "S_FALSE must never release a frame");

    assert_eq!(unsafe { ctx.poll_event_query(&query, 0) }, Ok(D3d11EventQueryStatus::Pending));
    assert!(source_frame_held, "S_OK with BOOL(0) must never release a frame");

    if unsafe { ctx.poll_event_query(&query, 0) } == Ok(D3d11EventQueryStatus::Completed) {
        source_frame_held = false;
    }
    assert!(!source_frame_held, "S_OK with BOOL(1) releases the frame");

    // Raw GetData returns HResult::S_FALSE intact (not collapsed to Ok(())).
    let mut done: BOOL = 0;
    let raw_hr = unsafe {
        ctx.GetData(
            &query,
            Some((&raw mut done).cast()),
            size_of::<BOOL>() as u32,
            D3D11_ASYNC_GETDATA_DONOTFLUSH.0,
        )
    };
    assert_eq!(raw_hr, HResult::S_FALSE);

    // Device error is surfaced distinctly via ID3D11DeviceContext4 as well.
    let ctx4: ID3D11DeviceContext4 = ctx.cast().expect("cast ID3D11DeviceContext4");
    assert_eq!(unsafe { ctx4.poll_event_query(&query, 0) }, Err(DXGI_ERROR_DEVICE_REMOVED));

    // Finite poll budget / timeout keeps the frame held when the query stays pending.
    let mut timed_out_frame_held = true;
    let mut polls = 0u32;
    while polls < 3 {
        polls += 1;
        match unsafe { ctx4.poll_event_query(&query, D3D11_ASYNC_GETDATA_DONOTFLUSH.0) } {
            Ok(D3d11EventQueryStatus::Completed) => {
                timed_out_frame_held = false;
                break;
            }
            Ok(D3d11EventQueryStatus::Pending) => {}
            Err(err) => panic!("unexpected error during timeout test: {err}"),
        }
    }
    assert!(timed_out_frame_held, "timed-out pending query must not release the frame");

    {
        let l = log.lock().unwrap();
        assert_eq!(
            l.getdata_flags,
            vec![
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0,
                0,
                0,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0,
                0,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0,
            ]
        );
        assert!(l.getdata_sizes.iter().all(|&n| n == size_of::<BOOL>() as u32));
    }

    drop(ctx4);
    drop(async_obj);
    drop(query);
    drop(ctx);
    drop(dev);
    assert_eq!(counters.query_drops.load(Ordering::SeqCst), 1);
    assert_eq!(counters.context_drops.load(Ordering::SeqCst), 1);
    assert_eq!(counters.device_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn mock_create_query_failure_preserves_none_slot_and_drops_cleanly() {
    let (dev, ctx, counters, _log) = make_mock_device_and_context(Some(HResult::E_OUTOFMEMORY));
    let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
    let mut query: Option<ID3D11Query> = None;
    let err = unsafe { dev.CreateQuery(&desc, Some(&mut query)) }.unwrap_err();
    assert_eq!(err, HResult::E_OUTOFMEMORY);
    assert!(query.is_none());
    drop(ctx);
    drop(dev);
    assert_eq!(counters.query_drops.load(Ordering::SeqCst), 0);
    assert_eq!(counters.context_drops.load(Ordering::SeqCst), 1);
    assert_eq!(counters.device_drops.load(Ordering::SeqCst), 1);
}

// ── Live D3D11 immediate-context tests (WARP + hardware when available) ───────────────────────

fn run_live_event_query_copy_fallback(driver: D3D_DRIVER_TYPE) -> ComResult<()> {
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None::<&ID3D11Device>,
            driver,
            ptr::null_mut(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }?;
    let device = device.expect("D3D11CreateDevice returned null device");
    let context = context.expect("D3D11CreateDevice returned null context");

    let tex_desc = D3D11_TEXTURE2D_DESC {
        Width: 64,
        Height: 64,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let pixels = vec![0xFFu8; 64 * 64 * 4];
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr().cast(),
        SysMemPitch: 64 * 4,
        SysMemSlicePitch: 0,
    };

    let mut src: Option<ID3D11Texture2D> = None;
    let mut dst: Option<ID3D11Texture2D> = None;
    unsafe {
        device.CreateTexture2D(&tex_desc, Some(&init), Some(&mut src))?;
        device.CreateTexture2D(&tex_desc, None, Some(&mut dst))?;
    }
    let mut held_src = Some(src.expect("source texture"));
    let dst = dst.expect("destination texture");

    let query_desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
    let mut query: Option<ID3D11Query> = None;
    unsafe { device.CreateQuery(&query_desc, Some(&mut query)) }?;
    let query = query.expect("event query");

    let mut actual_desc = D3D11_QUERY_DESC { Query: D3D11_QUERY(99), MiscFlags: 99 };
    unsafe { query.GetDesc(&mut actual_desc) };
    assert_eq!(actual_desc, query_desc);
    assert_eq!(unsafe { query.GetDataSize() }, size_of::<BOOL>() as u32);
    let async_iface: ID3D11Asynchronous = query.cast()?;
    assert_eq!(unsafe { async_iface.GetDataSize() }, size_of::<BOOL>() as u32);

    // Issue texture copy + event query End without using ID3D11Fence.
    unsafe {
        context.CopyResource(&dst, held_src.as_ref().unwrap());
        context.End(&query);
    }

    // Non-flushing poll preserves caller control of flushing and never releases while pending.
    match unsafe { context.poll_event_query(&query, D3D11_ASYNC_GETDATA_DONOTFLUSH.0) }? {
        D3d11EventQueryStatus::Pending => {
            assert!(held_src.is_some(), "pending query must keep source texture alive");
        }
        D3d11EventQueryStatus::Completed => {
            held_src = None;
        }
    }

    if held_src.is_some() {
        unsafe { context.Flush() };
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        while rune_core::time::now() < deadline {
            match unsafe { context.poll_event_query(&query, 0) }? {
                D3d11EventQueryStatus::Completed => {
                    held_src = None;
                    break;
                }
                D3d11EventQueryStatus::Pending => {
                    assert!(held_src.is_some());
                    std::thread::yield_now();
                }
            }
        }
    }
    assert!(held_src.is_none(), "event query did not complete before deadline");

    // Second pass exercising raw GetData + CopySubresourceRegion directly.
    let mut src2: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&tex_desc, Some(&init), Some(&mut src2)) }?;
    let src2 = src2.expect("second source texture");
    unsafe {
        context.CopySubresourceRegion(&dst, 0, 0, 0, 0, &src2, 0, None);
        context.End(&query);
        context.Flush();
    }
    let deadline = rune_core::time::now() + Duration::from_secs(5);
    let mut completed = false;
    while rune_core::time::now() < deadline {
        let mut done: BOOL = 0;
        let hr = unsafe {
            context.GetData(&query, Some((&raw mut done).cast()), size_of::<BOOL>() as u32, 0)
        };
        if hr.is_err() {
            return Err(hr);
        }
        if hr == HResult::S_OK && done != 0 {
            completed = true;
            break;
        }
        assert!(hr == HResult::S_FALSE || done == 0);
        std::thread::yield_now();
    }
    assert!(completed, "raw GetData event query did not complete before deadline");
    Ok(())
}

#[test]
fn warp_event_query_texture_copy_completes_and_respects_pending() {
    run_live_event_query_copy_fallback(D3D_DRIVER_TYPE_WARP)
        .expect("WARP D3D11 event query copy fallback");
}

#[test]
fn hardware_event_query_texture_copy_when_available() {
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let mut probe: Option<ID3D11Device> = None;
    let probe_res = unsafe {
        D3D11CreateDevice(
            None::<&ID3D11Device>,
            D3D_DRIVER_TYPE_HARDWARE,
            ptr::null_mut(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut probe),
            None,
            None,
        )
    };
    if probe_res.is_err() || probe.is_none() {
        return;
    }
    drop(probe);
    run_live_event_query_copy_fallback(D3D_DRIVER_TYPE_HARDWARE)
        .expect("hardware D3D11 event query copy fallback");
}
