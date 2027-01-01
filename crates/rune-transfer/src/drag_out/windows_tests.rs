use super::*;
use rune_core::com::IUnknown;
use rune_core::com::ole::IEnumFORMATETC;
use rune_win32::Win32::Foundation::FALSE;
use rune_win32::Win32::System::Com::DATADIR_GET;
use rune_win32::Win32::System::Ole::ReleaseStgMedium;

#[test]
fn format_cache_reuses_entries_and_caps_at_256() {
    let mut cache = FormatCache::new();
    let calls = Cell::new(0u16);
    let reg = |_: &str| {
        let n = calls.get() + 1;
        calls.set(n);
        0xC000 + n
    };
    let first = cache.get_or_register("text/uri-list", reg);
    assert_eq!(first, Some(0xC001));
    assert_eq!(cache.get_or_register("text/uri-list", reg), Some(0xC001));
    assert_eq!(cache.get_or_register("TEXT/URI-LIST", reg), Some(0xC001));
    assert_eq!(calls.get(), 1, "exact and case-variant lookups must reuse the cached format");

    // A failed registration (0) is not cached and does not consume a slot.
    assert_eq!(cache.get_or_register("application/x-fail", |_| 0), None);
    assert_eq!(cache.by_name.len(), 1);

    for i in 1..MAX_CUSTOM_FORMATS {
        let name = format!("application/x-rune-cap-{i}");
        assert!(cache.get_or_register(&name, reg).is_some());
    }
    assert_eq!(cache.by_name.len(), MAX_CUSTOM_FORMATS);
    let before = calls.get();
    assert_eq!(cache.get_or_register("application/x-rune-overflow", reg), None);
    assert_eq!(calls.get(), before, "overflow must not call RegisterClipboardFormatW");
    assert_eq!(cache.get_or_register("text/uri-list", reg), Some(0xC001), "existing entries stay reachable at the cap");
}

#[test]
fn populate_data_object_enumerates_and_reads_custom_formats_in_process() {
    let item = DragItem::new()
        .data("text/uri-list", "sftp://host/file.txt\r\n")
        .data("x-special/gnome-copied-files", "copy\nsftp://host/file.txt")
        .data("application/x-kde-cutselection", b"0".as_slice())
        .data("application/x-rune-test-id", b"drag-42".as_slice());

    // SAFETY: in-process COM/OLE data object test (no window, no DoDragDrop, no clipboard).
    unsafe {
        let _ole = OleGuard::init().expect("OleInitialize");
        let data = populate_data_object(&item).expect("IDataObject");
        let enumerated = enumerated_formats(&data);

        for (mime, expected) in [
            ("text/uri-list", b"sftp://host/file.txt\r\n".as_slice()),
            ("x-special/gnome-copied-files", b"copy\nsftp://host/file.txt".as_slice()),
            ("application/x-kde-cutselection", b"0".as_slice()),
            ("application/x-rune-test-id", b"drag-42".as_slice()),
        ] {
            let fmt = custom_format(mime).expect("registered clipboard format");
            assert!(enumerated.contains(&fmt), "EnumFormatEtc missing format {fmt} for {mime}; got {enumerated:?}");
            let got = read_data_object_format(&data, fmt);
            assert_eq!(got, expected, "payload mismatch for {mime}");
        }
    }
}

#[test]
fn drag_image_hotspot_sets_shdragimage_offset() {
    let img = DragImage::rgba(48, 48, &[255; 48 * 48 * 4]).unwrap().size(48.0, 48.0).hotspot(12.0, 18.0);
    let start = DragOutStart {
        path: "row".into(),
        item: DragItem::new().image(img.clone()),
        rect: [0.0, 0.0, 100.0, 30.0],
        bounds: [0.0, 0.0, 100.0, 30.0],
        press: (50.0, 60.0),
    };
    let shdi = drag_image(&img, &start, 1.0).expect("SHDRAGIMAGE");
    assert_eq!((shdi.ptOffset.x, shdi.ptOffset.y), (12, 18));
    // SAFETY: `shdi.hbmpDragImage` was created by `CreateDIBSection` above and is not handed to the shell.
    unsafe { rune_win32::Win32::Graphics::Gdi::DeleteObject(shdi.hbmpDragImage); }
}

#[test]
fn effects_map_operations_and_ignore_ask() {
    assert_eq!(effects(&DragItem::new()), DROPEFFECT_COPY);
    assert_eq!(effects(&DragItem::new().allow_move()), DROPEFFECT_COPY | DROPEFFECT_MOVE);
    assert_eq!(effects(&DragItem::new().allow(DragOperation::Ask)), DROPEFFECT_COPY);
    assert_eq!(
        effects(&DragItem::new().allow_move().allow(DragOperation::Ask)),
        DROPEFFECT_COPY | DROPEFFECT_MOVE,
    );
    assert_eq!(effects(&DragItem::new().operation(DragOperation::Ask)), DROPEFFECT_NONE);
}

#[test]
fn query_continue_drag_records_escape_and_release_separately() {
    let end = Arc::new(AtomicU8::new(SourceEnd::None as u8));
    let source = DropSourceCom::create(Arc::clone(&end));
    // SAFETY: calling our own in-process `IDropSource` implementation.
    unsafe {
        assert_eq!((source.vtbl().QueryContinueDrag)(source.as_raw(), FALSE, MK_LBUTTON), HResult::S_OK);
        assert_eq!(SourceEnd::from_raw(end.load(Ordering::Acquire)), SourceEnd::None);

        assert_eq!((source.vtbl().QueryContinueDrag)(source.as_raw(), FALSE, 0), HResult(DRAGDROP_S_DROP));
        assert_eq!(SourceEnd::from_raw(end.load(Ordering::Acquire)), SourceEnd::Released);

        assert_eq!((source.vtbl().QueryContinueDrag)(source.as_raw(), TRUE, MK_LBUTTON), HResult(DRAGDROP_S_CANCEL));
        assert_eq!(SourceEnd::from_raw(end.load(Ordering::Acquire)), SourceEnd::Escaped);

        // Escape takes precedence even if the left button was also up in the same call.
        end.store(SourceEnd::None as u8, Ordering::Release);
        assert_eq!((source.vtbl().QueryContinueDrag)(source.as_raw(), TRUE, 0), HResult(DRAGDROP_S_CANCEL));
        assert_eq!(SourceEnd::from_raw(end.load(Ordering::Acquire)), SourceEnd::Escaped);

        assert_eq!((source.vtbl().GiveFeedback)(source.as_raw(), DROPEFFECT_COPY), HResult(DRAGDROP_S_USEDEFAULTCURSORS));
        assert_eq!((source.vtbl().QueryContinueDrag)(ptr::null_mut(), FALSE, 0), HResult::E_POINTER);
        assert_eq!((source.vtbl().GiveFeedback)(ptr::null_mut(), DROPEFFECT_NONE), HResult::E_POINTER);
    }
}

#[test]
fn give_feedback_reports_deduplicated_action_changes_and_catches_panics() {
    use std::rc::Rc;
    let end = Arc::new(AtomicU8::new(SourceEnd::None as u8));
    let seen: Rc<RefCell<Vec<Option<DragOperation>>>> = Rc::default();
    let sink = Rc::clone(&seen);
    let source = DropSourceCom::create_with_action(
        Arc::clone(&end),
        Some(Box::new(move |op| sink.borrow_mut().push(op))),
    );
    // SAFETY: calling our own in-process `IDropSource` implementation on the creating thread.
    unsafe {
        // Initial None matches default, so no spurious callback.
        assert_eq!((source.vtbl().GiveFeedback)(source.as_raw(), DROPEFFECT_NONE), HResult(DRAGDROP_S_USEDEFAULTCURSORS));
        assert_eq!((source.vtbl().GiveFeedback)(source.as_raw(), DROPEFFECT_MOVE), HResult(DRAGDROP_S_USEDEFAULTCURSORS));
        assert_eq!((source.vtbl().GiveFeedback)(source.as_raw(), DROPEFFECT_MOVE), HResult(DRAGDROP_S_USEDEFAULTCURSORS));
        assert_eq!((source.vtbl().GiveFeedback)(source.as_raw(), DROPEFFECT_COPY), HResult(DRAGDROP_S_USEDEFAULTCURSORS));
        assert_eq!((source.vtbl().GiveFeedback)(source.as_raw(), DROPEFFECT_LINK), HResult(DRAGDROP_S_USEDEFAULTCURSORS));
        assert_eq!((source.vtbl().GiveFeedback)(source.as_raw(), DROPEFFECT_NONE), HResult(DRAGDROP_S_USEDEFAULTCURSORS));
    }
    assert_eq!(
        *seen.borrow(),
        [
            Some(DragOperation::Move),
            Some(DragOperation::Copy),
            Some(DragOperation::Link),
            None,
        ]
    );

    let panicking = DropSourceCom::create_with_action(
        end,
        Some(Box::new(|_| panic!("boom"))),
    );
    // SAFETY: calling our own in-process `IDropSource` implementation; panic is caught.
    unsafe {
        assert_eq!((panicking.vtbl().GiveFeedback)(panicking.as_raw(), DROPEFFECT_COPY), HResult(DRAGDROP_S_USEDEFAULTCURSORS));
    }
}

#[test]
fn drop_source_com_identity_refcount_and_clsid_match_contract() {
    assert_eq!(
        CLSID_DRAG_DROP_HELPER,
        Guid::from_sys(rune_win32::Win32::UI::Shell::CLSID_DragDropHelper),
    );
    let end = Arc::new(AtomicU8::new(SourceEnd::None as u8));
    let source = DropSourceCom::create(Arc::clone(&end));
    assert_eq!(Arc::strong_count(&end), 2);

    let unk = source.query_interface::<IUnknown>().expect("QI IUnknown");
    assert_eq!(unk.as_raw(), source.as_raw(), "IUnknown identity must match slot 0");
    let source2 = unk.query_interface::<IDropSource>().expect("QI IDropSource");
    assert_eq!(source2.as_raw(), source.as_raw());
    assert_eq!(source.query_interface::<IDataObject>().unwrap_err(), HResult::E_NOINTERFACE);

    // SAFETY: exercising raw `QueryInterface`, `AddRef`, and `Release` on a live `DropSourceCom`.
    unsafe {
        let mut out = ptr::without_provenance_mut::<c_void>(1);
        let bogus = Guid::from_u128(0xdeadbeef_0000_0000_0000_000000000001);
        assert_eq!(
            (source.vtbl().base.QueryInterface)(source.as_raw(), &bogus, &mut out),
            HResult::E_NOINTERFACE,
        );
        assert!(out.is_null(), "failed QI must zero *ppv");
        assert_eq!(
            (source.vtbl().base.QueryInterface)(source.as_raw(), &IUnknown::IID, ptr::null_mut()),
            HResult::E_POINTER,
        );

        let raw = source.as_raw();
        let vtbl = source.vtbl();
        // Currently held by `source`, `unk`, and `source2` (refcount 3).
        assert_eq!((vtbl.base.AddRef)(raw), 4);
        assert_eq!((vtbl.base.Release)(raw), 3);
    }

    drop(source2);
    drop(unk);
    assert_eq!(Arc::strong_count(&end), 2);
    drop(source);
    assert_eq!(Arc::strong_count(&end), 1, "final Release must drop DropSourceCom");
}

#[test]
fn outcome_distinguishes_escape_unaccepted_drop_and_ole_cancel() {
    assert_eq!(outcome(HResult(DRAGDROP_S_DROP), DROPEFFECT_COPY, SourceEnd::Released), DragOutcome::Copied);
    assert_eq!(outcome(HResult(DRAGDROP_S_DROP), DROPEFFECT_MOVE, SourceEnd::Released), DragOutcome::Moved);
    assert_eq!(outcome(HResult(DRAGDROP_S_DROP), DROPEFFECT_LINK, SourceEnd::Released), DragOutcome::Linked);
    // Target accepted in DragOver, then declined in Drop (DROPEFFECT_NONE).
    assert_eq!(outcome(HResult(DRAGDROP_S_DROP), DROPEFFECT_NONE, SourceEnd::Released), DragOutcome::NotAccepted);
    // Released where no target accepted: OLE returns DRAGDROP_S_CANCEL after QueryContinueDrag returned DRAGDROP_S_DROP.
    assert_eq!(outcome(HResult(DRAGDROP_S_CANCEL), DROPEFFECT_NONE, SourceEnd::Released), DragOutcome::NotAccepted);
    // User pressed Escape: QueryContinueDrag saw escape and returned DRAGDROP_S_CANCEL.
    assert_eq!(outcome(HResult(DRAGDROP_S_CANCEL), DROPEFFECT_NONE, SourceEnd::Escaped), DragOutcome::Escaped);
    // OLE aborted without Escape or button release (e.g. capture loss / WM_CANCELMODE).
    assert_eq!(outcome(HResult(DRAGDROP_S_CANCEL), DROPEFFECT_NONE, SourceEnd::None), DragOutcome::Cancelled);
    // Unexpected OLE error HRESULT always maps to Cancelled.
    assert_eq!(outcome(HResult::E_UNEXPECTED, DROPEFFECT_NONE, SourceEnd::Released), DragOutcome::Cancelled);
    assert_eq!(outcome(HResult::E_UNEXPECTED, DROPEFFECT_NONE, SourceEnd::Escaped), DragOutcome::Cancelled);
}

unsafe fn read_data_object_format(data: &ComPtr<IDataObject>, fmt: u16) -> Vec<u8> {
    let query = FORMATETC {
        cfFormat: fmt,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    let mut stg = STGMEDIUM::default();
    // SAFETY: caller ensures COM/OLE is initialized and `data` is a live `IDataObject`.
    unsafe {
        let hr = (data.vtbl().GetData)(data.as_raw(), &query, &mut stg);
        assert_eq!(hr, HResult::S_OK, "GetData failed: {hr:?}");
        assert_eq!(stg.tymed, TYMED_HGLOBAL as u32);
        let h = stg.u.hGlobal;
        let size = rune_win32::Win32::System::Memory::GlobalSize(h);
        let ptr = rune_win32::Win32::System::Memory::GlobalLock(h);
        assert!(!ptr.is_null());
        let got = std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
        rune_win32::Win32::System::Memory::GlobalUnlock(h);
        ReleaseStgMedium(&mut stg);
        got
    }
}

unsafe fn enumerated_formats(data: &ComPtr<IDataObject>) -> Vec<u16> {
    let mut raw_enum: *mut c_void = ptr::null_mut();
    // SAFETY: caller ensures COM/OLE is initialized and `data` is a live `IDataObject`.
    unsafe {
        let hr = (data.vtbl().EnumFormatEtc)(data.as_raw(), DATADIR_GET as u32, &mut raw_enum);
        assert_eq!(hr, HResult::S_OK, "EnumFormatEtc failed: {hr:?}");
        let enumerator = ComPtr::<IEnumFORMATETC>::from_raw(raw_enum).expect("IEnumFORMATETC");
        let mut enumerated = Vec::new();
        let mut slot = FORMATETC::default();
        let mut fetched = 0u32;
        while (enumerator.vtbl().Next)(enumerator.as_raw(), 1, &mut slot, &mut fetched)
            == HResult::S_OK
            && fetched == 1
        {
            enumerated.push(slot.cfFormat);
            fetched = 0;
        }
        enumerated
    }
}

#[test]
fn populate_data_object_maps_html_rtf_and_plain_to_native_formats() {
    let html_fragment = "<b>Héllo 🦀</b>";
    let rtf_payload = br"{\rtf1\ansi\b Hello\b0}";
    let item = DragItem::new()
        .data("text/html; charset=utf-8", html_fragment)
        .data("text/rtf", rtf_payload.as_slice())
        .data("text/plain", "Héllo 🦀")
        .data("application/x-rune-custom-drag", b"custom-1".as_slice());

    // SAFETY: in-process COM/OLE data object test (no window, no DoDragDrop, no clipboard).
    unsafe {
        let _ole = OleGuard::init().expect("OleInitialize");
        let data = populate_data_object(&item).expect("IDataObject");
        let formats = enumerated_formats(&data);

        assert!(formats.contains(&html_format()), "missing HTML Format in {formats:?}");
        assert!(formats.contains(&rtf_format()), "missing Rich Text Format in {formats:?}");
        assert!(formats.contains(&CF_UNICODETEXT), "missing CF_UNICODETEXT in {formats:?}");
        let custom_fmt = custom_format("application/x-rune-custom-drag").expect("custom format");
        assert!(formats.contains(&custom_fmt), "missing custom format in {formats:?}");

        let raw_html_mime = rune_win32::Win32::System::DataExchange::RegisterClipboardFormatW(
            wide("text/html; charset=utf-8").as_ptr(),
        ) as u16;
        let raw_rtf_mime = rune_win32::Win32::System::DataExchange::RegisterClipboardFormatW(
            wide("text/rtf").as_ptr(),
        ) as u16;
        assert!(!formats.contains(&raw_html_mime), "must not expose raw text/html MIME format");
        assert!(!formats.contains(&raw_rtf_mime), "must not expose raw text/rtf MIME format");

        let raw_html = read_data_object_format(&data, html_format());
        let nul_pos = raw_html.iter().position(|&b| b == 0).unwrap_or(raw_html.len());
        let cf_str = std::str::from_utf8(&raw_html[..nul_pos]).expect("UTF-8 CF_HTML");
        assert!(cf_str.starts_with("Version:0.9\r\nStartHTML:"), "{cf_str}");
        let start_frag: usize = cf_str
            .lines()
            .find_map(|l| l.strip_prefix("StartFragment:"))
            .expect("StartFragment")
            .parse()
            .expect("numeric StartFragment");
        let end_frag: usize = cf_str
            .lines()
            .find_map(|l| l.strip_prefix("EndFragment:"))
            .expect("EndFragment")
            .parse()
            .expect("numeric EndFragment");
        assert_eq!(&cf_str[start_frag..end_frag], html_fragment);
        assert_eq!(
            crate::clipboard::html::unpack_cf_html(&raw_html).as_deref(),
            Some(html_fragment),
        );

        let raw_rtf = read_data_object_format(&data, rtf_format());
        assert_eq!(raw_rtf.as_slice(), rtf_payload.as_slice());

        let raw_text = read_data_object_format(&data, CF_UNICODETEXT);
        assert_eq!(
            crate::clipboard::windows::decode_utf16_nul(&raw_text).as_deref(),
            Some("Héllo 🦀"),
        );

        let raw_custom = read_data_object_format(&data, custom_fmt);
        assert_eq!(raw_custom.as_slice(), b"custom-1".as_slice());

        // DragItem::text takes precedence over data("text/plain", ...), already-wrapped CF_HTML
        // is not double-wrapped, and application/rtf maps to "Rich Text Format".
        let pre_wrapped = crate::clipboard::html::pack_cf_html("<i>pre</i>");
        let second = DragItem::new()
            .text("from-setter")
            .data("text/plain", "from-data")
            .data("TEXT/HTML", pre_wrapped.as_bytes())
            .data("application/rtf", rtf_payload.as_slice());
        let data2 = populate_data_object(&second).expect("IDataObject 2");

        let raw_text2 = read_data_object_format(&data2, CF_UNICODETEXT);
        assert_eq!(
            crate::clipboard::windows::decode_utf16_nul(&raw_text2).as_deref(),
            Some("from-setter"),
        );
        let raw_html2 = read_data_object_format(&data2, html_format());
        let nul_pos2 = raw_html2.iter().position(|&b| b == 0).unwrap_or(raw_html2.len());
        let cf_str2 = std::str::from_utf8(&raw_html2[..nul_pos2]).expect("UTF-8 CF_HTML");
        assert_eq!(cf_str2.matches("Version:0.9\r\nStartHTML:").count(), 1);
        assert_eq!(
            crate::clipboard::html::unpack_cf_html(&raw_html2).as_deref(),
            Some("<i>pre</i>"),
        );
        let raw_rtf2 = read_data_object_format(&data2, rtf_format());
        assert_eq!(raw_rtf2.as_slice(), rtf_payload.as_slice());
    }
}

#[test]
fn populate_data_object_writes_native_url_formats_and_text_fallback() {
    // 1. ASCII URL with title -> UniformResourceLocatorW + UniformResourceLocator + CF_UNICODETEXT.
    let item = DragItem::new().url_with_title("https://example.com/docs?q=1#top", "Example Docs");
    // SAFETY: in-process COM/OLE data object test (no window, no DoDragDrop, no clipboard).
    unsafe {
        let _ole = OleGuard::init().expect("OleInitialize");
        let data = populate_data_object(&item).expect("IDataObject");
        let formats = enumerated_formats(&data);

        assert!(formats.contains(&url_w_format()), "missing UniformResourceLocatorW in {formats:?}");
        assert!(formats.contains(&url_a_format()), "missing UniformResourceLocator in {formats:?}");
        assert!(formats.contains(&CF_UNICODETEXT), "missing CF_UNICODETEXT in {formats:?}");

        let raw_w = read_data_object_format(&data, url_w_format());
        let expected_w = crate::clipboard::windows::encode_utf16_nul("https://example.com/docs?q=1#top");
        assert!(raw_w.starts_with(&expected_w), "UTF-16LE NUL payload mismatch");
        assert_eq!(
            crate::clipboard::windows::decode_url_w(&raw_w).as_deref(),
            Some("https://example.com/docs?q=1#top"),
        );

        let raw_a = read_data_object_format(&data, url_a_format());
        assert!(raw_a.starts_with(b"https://example.com/docs?q=1#top\0"));
        assert_eq!(
            crate::clipboard::windows::decode_url_a(&raw_a).as_deref(),
            Some("https://example.com/docs?q=1#top"),
        );

        let raw_text = read_data_object_format(&data, CF_UNICODETEXT);
        assert_eq!(
            crate::clipboard::windows::decode_utf16_nul(&raw_text).as_deref(),
            Some("https://example.com/docs?q=1#top"),
        );

        // 2. Non-ASCII URL writes UniformResourceLocatorW + CF_UNICODETEXT, omitting ANSI format.
        let unicode_item = DragItem::new().url("https://example.com/café");
        let data_u = populate_data_object(&unicode_item).expect("unicode URL IDataObject");
        let formats_u = enumerated_formats(&data_u);
        assert!(formats_u.contains(&url_w_format()));
        assert!(!formats_u.contains(&url_a_format()), "non-ASCII URL must omit ANSI UniformResourceLocator");
        assert!(formats_u.contains(&CF_UNICODETEXT));
        let raw_u = read_data_object_format(&data_u, url_w_format());
        assert_eq!(
            crate::clipboard::windows::decode_url_w(&raw_u).as_deref(),
            Some("https://example.com/café"),
        );

        // 3. Explicit DragItem::text overrides CF_UNICODETEXT fallback while keeping native URL formats.
        let titled = DragItem::new()
            .url("https://example.com/guide")
            .text("Custom Link Text");
        let data_t = populate_data_object(&titled).expect("titled URL IDataObject");
        assert_eq!(
            crate::clipboard::windows::decode_utf16_nul(&read_data_object_format(&data_t, CF_UNICODETEXT)).as_deref(),
            Some("Custom Link Text"),
        );
        assert_eq!(
            crate::clipboard::windows::decode_url_w(&read_data_object_format(&data_t, url_w_format())).as_deref(),
            Some("https://example.com/guide"),
        );

        // 4. Non-file text/uri-list custom data also emits native URL formats + CF_UNICODETEXT fallback.
        let from_uri = DragItem::new().data("text/uri-list", "https://example.com/from-uri\r\n");
        let data_uri = populate_data_object(&from_uri).expect("uri-list IDataObject");
        let formats_uri = enumerated_formats(&data_uri);
        assert!(formats_uri.contains(&url_w_format()));
        assert!(formats_uri.contains(&url_a_format()));
        assert!(formats_uri.contains(&CF_UNICODETEXT));
        assert_eq!(
            crate::clipboard::windows::decode_url_w(&read_data_object_format(&data_uri, url_w_format())).as_deref(),
            Some("https://example.com/from-uri"),
        );

        // 5. Local file drags keep CF_HDROP and do not emit UniformResourceLocatorW.
        let file_item = DragItem::new().file(r"C:\tmp\example.txt");
        let data_file = populate_data_object(&file_item).expect("file IDataObject");
        let formats_file = enumerated_formats(&data_file);
        assert!(!formats_file.contains(&url_w_format()));
        assert!(!formats_file.contains(&url_a_format()));
    }
}

fn decode_hdrop(raw: &[u8]) -> Vec<String> {
    assert!(raw.len() >= 22, "CF_HDROP buffer too short: {}", raw.len());
    assert_eq!(&raw[0..4], &20u32.to_le_bytes());
    assert_eq!(&raw[16..20], &1u32.to_le_bytes());
    let units: Vec<u16> =
        raw[20..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let mut paths = Vec::new();
    let mut idx = 0;
    while idx < units.len() {
        let end = units[idx..].iter().position(|&u| u == 0).expect("NUL-terminated CF_HDROP path");
        if end == 0 {
            idx += 1;
            break;
        }
        paths.push(String::from_utf16_lossy(&units[idx..idx + end]));
        idx += end + 1;
    }
    assert!(units[idx..].iter().all(|&u| u == 0), "trailing non-zero bytes after double-NUL");
    paths
}

#[test]
fn cf_hdrop_rejects_interior_nul_injection_and_skips_empty_paths() {
    let only_invalid = DragItem::new()
        .file("")
        .file("\0")
        .file("C:\\Windows\\notepad.exe\0C:\\evil\\payload.exe");
    assert!(drop_files(&only_invalid).is_none());

    let mixed = DragItem::new()
        .file("")
        .file("C:\\Windows\\notepad.exe\0C:\\evil\\payload.exe")
        .file("C:/nonexistent-rune-test-a/first.txt")
        .file(r"D:\nonexistent-rune-test-b\second.txt");
    let expected = vec![
        r"C:\nonexistent-rune-test-a\first.txt".to_owned(),
        r"D:\nonexistent-rune-test-b\second.txt".to_owned(),
    ];

    let h = drop_files(&mixed).expect("valid CF_HDROP");
    // SAFETY: `h` is a newly allocated owned `HGLOBAL` returned by `drop_files`.
    let raw_drop = unsafe {
        let size = rune_win32::Win32::System::Memory::GlobalSize(h);
        let ptr = rune_win32::Win32::System::Memory::GlobalLock(h);
        assert!(!ptr.is_null());
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
        rune_win32::Win32::System::Memory::GlobalUnlock(h);
        rune_win32::Win32::Foundation::GlobalFree(h);
        bytes
    };
    assert_eq!(decode_hdrop(&raw_drop), expected);

    // SAFETY: in-process COM/OLE data object test (no window, no DoDragDrop, no clipboard).
    unsafe {
        let _ole = OleGuard::init().expect("OleInitialize");

        let data_empty = populate_data_object(&only_invalid).expect("IDataObject");
        let empty_fmts = enumerated_formats(&data_empty);
        assert!(!empty_fmts.contains(&CF_HDROP));
        assert!(!empty_fmts.contains(&CF_UNICODETEXT));

        let data_mixed = populate_data_object(&mixed).expect("IDataObject");
        assert_eq!(decode_hdrop(&read_data_object_format(&data_mixed, CF_HDROP)), expected);
        assert_eq!(
            crate::clipboard::windows::decode_utf16_nul(&read_data_object_format(
                &data_mixed,
                CF_UNICODETEXT,
            ))
            .as_deref(),
            Some(r"C:\nonexistent-rune-test-a\first.txt"),
        );

        let invalid_with_url = DragItem::new()
            .file("")
            .file("C:\\a.txt\0C:\\evil.exe")
            .url("https://example.com/fallback");
        let data_url = populate_data_object(&invalid_with_url).expect("IDataObject");
        assert_eq!(
            crate::clipboard::windows::decode_url_w(&read_data_object_format(
                &data_url,
                url_w_format(),
            ))
            .as_deref(),
            Some("https://example.com/fallback"),
        );
        assert_eq!(
            crate::clipboard::windows::decode_utf16_nul(&read_data_object_format(
                &data_url,
                CF_UNICODETEXT,
            ))
            .as_deref(),
            Some("https://example.com/fallback"),
        );
    }
}

#[test]
fn drag_image_dib_layout_validates_dimensions_scale_and_hotspot() {
    let bounds = [0.0, 0.0, 100.0, 40.0];
    let press = (50.0, 60.0);
    let centered = DragImage::png(Vec::new());

    // Zero, out-of-range i32, overflowing, and > 64 MiB dimensions are rejected.
    for (w, h) in [
        (0, 16),
        (16, 0),
        (i32::MAX as u32 + 1, 1),
        (1, i32::MAX as u32 + 1),
        (u32::MAX, u32::MAX),
        (65_536, 65_536),
        (4_096, 4_097),
    ] {
        assert_eq!(drag_image_dib_layout(w, h, &centered, bounds, press, 1.0), None);
    }

    // Exact 64 MiB cap (4096 x 4096 x 4) succeeds with top-down negative height.
    assert_eq!(
        drag_image_dib_layout(4_096, 4_096, &centered, bounds, press, 1.0),
        Some((4_096, 4_096, -4_096, MAX_DRAG_IMAGE_DIB_BYTES, (2_048, 2_048))),
    );

    // Non-finite or non-positive scales fall back to 1.0.
    for bad_scale in [0.0, -0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            drag_image_dib_layout(48, 32, &centered, bounds, press, bad_scale),
            Some((48, 32, -32, 48 * 32 * 4, (24, 16))),
        );
    }

    // Extreme subnormal scale producing an infinite frame falls back to a finite 0 offset.
    assert_eq!(
        drag_image_dib_layout(100, 100, &centered, bounds, press, f32::MIN_POSITIVE),
        Some((100, 100, -100, 100 * 100 * 4, (0, 0))),
    );

    // Hotspots clamp to 0..=w and 0..=h, and non-finite press/size coordinates fall back to 0.
    let out_of_bounds = DragImage::png(Vec::new()).size(48.0, 32.0).hotspot(-10.0, 200.0);
    assert_eq!(
        drag_image_dib_layout(48, 32, &out_of_bounds, bounds, press, 1.0),
        Some((48, 32, -32, 48 * 32 * 4, (0, 32))),
    );
    let non_finite_size =
        DragImage::png(Vec::new()).size(f32::NAN, f32::INFINITY).hotspot(10.0, 10.0);
    assert_eq!(
        drag_image_dib_layout(48, 32, &non_finite_size, bounds, press, 1.0),
        Some((48, 32, -32, 48 * 32 * 4, (0, 0))),
    );
    assert_eq!(
        drag_image_dib_layout(48, 32, &centered, bounds, (f32::NAN, f32::INFINITY), 1.0),
        Some((48, 32, -32, 48 * 32 * 4, (0, 0))),
    );
}

#[test]
fn populate_data_object_files_only_omits_path_text_but_keeps_explicit_payloads() {
    let path = r"C:\nonexistent-rune-test-a\report.pdf";
    let only = DragItem::new().file(path).files_only();
    let explicit = DragItem::new()
        .file(path)
        .files_only()
        .text("report.pdf")
        .png(b"PNG".as_slice())
        .data("application/x-rune-files-only", b"ok".as_slice());

    // SAFETY: in-process COM/OLE data object test (no window, no DoDragDrop, no clipboard).
    unsafe {
        let _ole = OleGuard::init().expect("OleInitialize");

        let data_only = populate_data_object(&only).expect("IDataObject");
        let fmts_only = enumerated_formats(&data_only);
        assert!(fmts_only.contains(&CF_HDROP));
        assert!(!fmts_only.contains(&CF_UNICODETEXT));
        assert_eq!(
            decode_hdrop(&read_data_object_format(&data_only, CF_HDROP)),
            vec![path.to_owned()],
        );

        let data_explicit = populate_data_object(&explicit).expect("IDataObject");
        let fmts_explicit = enumerated_formats(&data_explicit);
        assert!(fmts_explicit.contains(&CF_HDROP));
        assert!(fmts_explicit.contains(&CF_UNICODETEXT));
        assert_eq!(
            crate::clipboard::windows::decode_utf16_nul(&read_data_object_format(
                &data_explicit,
                CF_UNICODETEXT,
            ))
            .as_deref(),
            Some("report.pdf"),
        );
        let png_fmt = png_format();
        if png_fmt != 0 {
            assert_eq!(read_data_object_format(&data_explicit, png_fmt), b"PNG");
        }
        let custom_fmt = custom_format("application/x-rune-files-only").expect("custom format");
        assert_eq!(read_data_object_format(&data_explicit, custom_fmt), b"ok");
    }
}
