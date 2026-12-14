use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::*;
use crate::{Cx, El, Env, Runtime, el};

fn temp_path(tag: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("rune-file-handle-{tag}-{}-{n}.bin", std::process::id()))
}

#[test]
fn path_handle_reads_writes_truncates_and_exposes_metadata() {
    let path = temp_path("roundtrip");
    let handle = FileHandle::from_path(&path);
    assert_eq!(handle.path(), Some(path.as_path()));
    assert_eq!(handle.name(), path.file_name().unwrap().to_str().unwrap());

    // Write via streaming writer, then read via streaming reader.
    {
        let mut w = handle.writer().expect("create temp file");
        w.write_all(b"initial longer payload 1234567890").unwrap();
        w.flush().unwrap();
    }
    let mut buf = String::new();
    handle.reader().unwrap().read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "initial longer payload 1234567890");

    // Subsequent writer replaces (truncates) instead of leaving trailing bytes.
    {
        let mut w = handle.writer().unwrap();
        w.write_all(b"short").unwrap();
    }
    assert_eq!(handle.read_bytes().unwrap(), b"short");

    // Async write + read round-trip.
    rune_core::task::block_on(handle.write(b"async-payload")).unwrap();
    assert_eq!(rune_core::task::block_on(handle.read()).unwrap(), b"async-payload");

    // Debug shows name and path, never file contents.
    let dbg = format!("{handle:?}");
    assert!(dbg.contains(handle.name()));
    assert!(!dbg.contains("async-payload"));

    std::fs::remove_file(&path).ok();
}

#[test]
fn memory_handle_has_no_path_and_shares_state_across_clones() {
    let handle = FileHandle::from_bytes("录音.txt", b"hello".to_vec());
    let clone = handle.clone();
    assert_eq!(handle.name(), "录音.txt");
    assert_eq!(handle.path(), None);
    assert_eq!(handle.read_bytes().unwrap(), b"hello");

    // Streaming writer replaces contents and is visible through clones.
    {
        let mut w = clone.writer().unwrap();
        w.write_all(b"hi").unwrap();
    }
    let mut out = Vec::new();
    handle.reader().unwrap().read_to_end(&mut out).unwrap();
    assert_eq!(out, b"hi");

    rune_core::task::block_on(handle.write(b"updated")).unwrap();
    assert_eq!(rune_core::task::block_on(clone.read()).unwrap(), b"updated");

    let dbg = format!("{handle:?}");
    assert!(dbg.contains("录音.txt"));
    assert!(!dbg.contains("updated"));
    assert!(!dbg.contains("path"));
}

struct FakeDocProvider {
    data: Arc<Mutex<Vec<u8>>>,
    writable: bool,
}

struct FakeDocWriter(Arc<Mutex<Vec<u8>>>);
impl Write for FakeDocWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl FileHandleProvider for FakeDocProvider {
    fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(io::Cursor::new(self.data.lock().unwrap().clone())))
    }
    fn writer(&self) -> io::Result<Box<dyn Write + Send>> {
        if !self.writable {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "read-only document"));
        }
        self.data.lock().unwrap().clear();
        Ok(Box::new(FakeDocWriter(Arc::clone(&self.data))))
    }
}

struct ReadOnlyDocProvider(Vec<u8>);
impl FileHandleProvider for ReadOnlyDocProvider {
    fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(io::Cursor::new(self.0.clone())))
    }
}

#[test]
fn provider_handle_simulates_pathless_document_read_and_write() {
    let backing = Arc::new(Mutex::new(b"content://doc-initial".to_vec()));
    let handle = FileHandle::from_provider("report.pdf", FakeDocProvider { data: Arc::clone(&backing), writable: true });
    assert_eq!(handle.name(), "report.pdf");
    assert!(handle.path().is_none());
    assert_eq!(handle.read_bytes().unwrap(), b"content://doc-initial");

    handle.write_bytes(b"replaced").unwrap();
    assert_eq!(backing.lock().unwrap().as_slice(), b"replaced");
    assert_eq!(rune_core::task::block_on(handle.read()).unwrap(), b"replaced");

    // Default FileHandleProvider::writer returns Unsupported.
    let ro = FileHandle::from_provider("readonly.bin", ReadOnlyDocProvider(b"abc".to_vec()));
    assert_eq!(ro.read_bytes().unwrap(), b"abc");
    let err = ro.writer().err().expect("default writer is read-only");
    assert_eq!(err.kind(), io::ErrorKind::Unsupported);
}

#[derive(Default)]
struct PickerState {
    single: Vec<Result<Option<FileHandle>, String>>,
    many: Vec<Result<Option<Vec<FileHandle>>, String>>,
    paths: Vec<Result<Option<PathBuf>, String>>,
}

fn picker_view(_: &PickerState, _: &mut Cx<PickerState>) -> El {
    el().key("pick").size(80.0, 20.0).on_press(|_: &mut PickerState, tx: &mut Tx| {
        let options = FileDialogOptions { title: "Pick".into(), ..Default::default() }.filter("Text", &["txt"]);
        tx.pick_file(options, |s: &mut PickerState, res, _| s.single.push(res.map_err(|e| e.0)));
    })
}

fn press_picker(rt: &mut Runtime<PickerState>) {
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn pick_file_and_save_file_work_with_both_path_and_handle_resolvers() {
    let mut rt = Runtime::new(PickerState::default(), picker_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.file_dialog_handles());

    // 1. Desktop / headless path resolver answers pick_file with a path-backed FileHandle.
    press_picker(&mut rt);
    assert!(rt.file_dialog_handles());
    assert!(!rt.file_dialog_multiple());
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        serde_json::json!({ "kind": "open", "handles": true, "title": "Pick", "filters": [{ "name": "Text", "extensions": ["txt"] }] })
    );
    rt.resolve_file_dialog(Some(PathBuf::from("/docs/notes.txt"))).unwrap();
    assert!(!rt.file_dialog_handles());
    rt.frame(2.0 / 60.0);
    let h = rt.state.single[0].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(h.name(), "notes.txt");
    assert_eq!(h.path(), Some(Path::new("/docs/notes.txt")));

    // 2. Host handle resolver answers pick_file with a pathless document handle.
    press_picker(&mut rt);
    let doc = FileHandle::from_bytes("cloud.txt", b"from-provider".to_vec());
    rt.resolve_file_dialog_handle(Some(doc)).unwrap();
    rt.frame(4.0 / 60.0);
    let h = rt.state.single[1].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(h.name(), "cloud.txt");
    assert_eq!(h.path(), None);
    assert_eq!(h.read_bytes().unwrap(), b"from-provider");

    // 3. Cancellation answers Ok(None).
    press_picker(&mut rt);
    rt.resolve_file_dialog_handle(None).unwrap();
    rt.frame(6.0 / 60.0);
    assert!(rt.state.single[2].as_ref().unwrap().is_none());

    // 4. pick_save_file sets Save kind + handles flag and accepts writable pathless handle.
    rt.update(|_, tx| {
        let opts = FileDialogOptions { file_name: Some("export.json".into()), ..Default::default() };
        tx.pick_save_file(opts, |s: &mut PickerState, res, _| s.single.push(res.map_err(|e| e.0)));
    });
    assert_eq!(rt.file_dialog().map(|(k, o)| (k, o.file_name.clone())), Some((FileDialogKind::Save, Some("export.json".into()))));
    assert!(rt.file_dialog_handles());
    let sink = FileHandle::from_bytes("export.json", Vec::new());
    rt.resolve_file_dialog_handle(Some(sink.clone())).unwrap();
    rt.frame(7.0 / 60.0);
    let saved = rt.state.single[3].as_ref().unwrap().as_ref().unwrap();
    saved.write_bytes(b"{\"ok\":true}").unwrap();
    assert_eq!(sink.read_bytes().unwrap(), b"{\"ok\":true}");
}

#[test]
fn pick_files_delivers_multiple_handles_and_rejects_pathless_handles_on_path_dialogs() {
    let mut rt = Runtime::new(PickerState::default(), picker_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Multi-file handle dialog.
    rt.update(|_, tx| {
        tx.pick_files(FileDialogOptions::default(), |s: &mut PickerState, res, _| s.many.push(res.map_err(|e| e.0)));
    });
    assert!(rt.file_dialog_handles());
    assert!(rt.file_dialog_multiple());
    assert_eq!(rt.file_dialog_json().unwrap()["handles"], serde_json::json!(true));
    assert_eq!(rt.file_dialog_json().unwrap()["multiple"], serde_json::json!(true));
    rt.resolve_file_dialog_handles(Some(vec![
        FileHandle::from_bytes("a.bin", vec![1; 22]),
        FileHandle::from_bytes("b.bin", vec![2; 64]),
    ])).unwrap();
    rt.frame(1.0 / 60.0);
    let picked = rt.state.many[0].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(picked.len(), 2);
    assert_eq!(picked[0].name(), "a.bin");
    assert_eq!(picked[0].read_bytes().unwrap().len(), 22);
    assert_eq!(picked[1].name(), "b.bin");
    assert_eq!(picked[1].read_bytes().unwrap().len(), 64);

    // Path-only dialog (Tx::open_file) rejects pathless handles instead of silently cancelling.
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut PickerState, res, _| s.paths.push(res.map_err(|e| e.0)));
    });
    assert!(!rt.file_dialog_handles());
    assert!(rt.file_dialog_json().unwrap().get("handles").is_none());
    assert!(rt.resolve_file_dialog_handle(Some(FileHandle::from_bytes("mem.txt", b"x".to_vec()))).is_err());
    assert!(rt.file_dialog().is_some(), "rejected handle leaves the path dialog open");
    // A path-backed handle is accepted for a path dialog.
    rt.resolve_file_dialog_handle(Some(FileHandle::from_path("/tmp/ok.txt"))).unwrap();
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.paths, [Ok(Some(PathBuf::from("/tmp/ok.txt")))]);
}

#[test]
fn file_dialogs_async_pick_methods_work_with_scripted_and_handle_fixtures() {
    let path_fixtures = FileDialogs::scripted([
        ScriptedFileDialog { kind: FileDialogKind::Open, path: Some(PathBuf::from("/fixture/a.csv")) },
        ScriptedFileDialog { kind: FileDialogKind::Save, path: None },
    ]);
    let h = rune_core::task::block_on(path_fixtures.pick_file(FileDialogOptions::default())).unwrap().unwrap();
    assert_eq!(h.name(), "a.csv");
    assert_eq!(h.path(), Some(Path::new("/fixture/a.csv")));
    assert!(rune_core::task::block_on(path_fixtures.pick_save_file(FileDialogOptions::default())).unwrap().is_none());

    let handle_fixtures = FileDialogs::scripted_handles([
        (FileDialogKind::Open, true, Some(vec![FileHandle::from_bytes("one.txt", b"1".to_vec()), FileHandle::from_bytes("two.txt", b"2".to_vec())])),
        (FileDialogKind::Save, false, Some(vec![FileHandle::from_bytes("out.txt", Vec::new())])),
    ]);
    let many = rune_core::task::block_on(handle_fixtures.pick_files(FileDialogOptions::default())).unwrap().unwrap();
    assert_eq!(many.len(), 2);
    assert_eq!(many[0].read_bytes().unwrap(), b"1");
    assert_eq!(many[1].read_bytes().unwrap(), b"2");
    let save = rune_core::task::block_on(handle_fixtures.pick_save_file(FileDialogOptions::default())).unwrap().unwrap();
    save.write_bytes(b"saved").unwrap();
    assert_eq!(save.read_bytes().unwrap(), b"saved");
}

#[test]
fn file_handle_metadata_extension_mime_and_size_work_across_backends() {
    // In-memory handle: extension, dynamic size, and with_mime sharing the buffer.
    let mem = FileHandle::from_bytes("archive.tar.gz", b"abcdef".to_vec());
    assert_eq!(mem.extension(), Some("gz"));
    assert_eq!(mem.mime(), None);
    assert_eq!(mem.size(), Some(6));

    let typed = mem.clone().with_mime("application/gzip");
    assert_eq!(typed.mime(), Some("application/gzip"));
    assert_eq!(typed.size(), Some(6));
    typed.write_bytes(b"1234567890").unwrap();
    assert_eq!(mem.size(), Some(10));
    assert_eq!(typed.clone().with_mime("").mime(), None);

    assert_eq!(FileHandle::from_bytes("README", Vec::new()).extension(), None);
    assert_eq!(FileHandle::from_bytes(".gitignore", Vec::new()).extension(), None);

    // Path-backed handle: extension and disk size via metadata.
    let path = temp_path("meta");
    let ph = FileHandle::from_path(&path);
    assert_eq!(ph.extension(), Some("bin"));
    assert_eq!(ph.mime(), None);
    assert_eq!(ph.size(), None, "non-existent path returns None");
    ph.write_bytes(b"0123456789").unwrap();
    assert_eq!(ph.size(), Some(10));
    std::fs::remove_file(&path).ok();

    // Custom FileHandleProvider with mime and size.
    struct MetaProvider;
    impl FileHandleProvider for MetaProvider {
        fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
            Ok(Box::new(io::Cursor::new(b"hi".to_vec())))
        }
        fn mime(&self) -> Option<&str> { Some("text/plain") }
        fn size(&self) -> Option<u64> { Some(2) }
    }
    let prov = FileHandle::from_provider("note.txt", MetaProvider);
    assert_eq!(prov.extension(), Some("txt"));
    assert_eq!(prov.mime(), Some("text/plain"));
    assert_eq!(prov.size(), Some(2));
    assert_eq!(prov.path(), None);
}

fn assert_ranged_reads(handle: &FileHandle, expected: &[u8]) {
    // 1. Offset 0 (prefix).
    assert_eq!(handle.read_range_bytes(0, 5).unwrap(), &expected[..5]);
    assert_eq!(rune_core::task::block_on(handle.read_range(0, 5)).unwrap(), &expected[..5]);

    // 2. Mid-file range.
    assert_eq!(handle.read_range_bytes(7, 11).unwrap(), &expected[7..18]);
    assert_eq!(rune_core::task::block_on(handle.read_range(7, 11)).unwrap(), &expected[7..18]);

    // 3. Range extending past EOF returns only the remaining bytes.
    let tail_offset = (expected.len() - 6) as u64;
    assert_eq!(handle.read_range_bytes(tail_offset, 64).unwrap(), &expected[expected.len() - 6..]);
    assert_eq!(
        rune_core::task::block_on(handle.read_range(tail_offset, 64)).unwrap(),
        &expected[expected.len() - 6..]
    );

    // 4. Offset exactly at EOF and well past EOF (including i64::MAX and u64::MAX) return empty Vec.
    let eof = expected.len() as u64;
    assert!(handle.read_range_bytes(eof, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(eof, 16)).unwrap().is_empty());
    assert!(handle.read_range_bytes(eof + 1024, 16).unwrap().is_empty());
    assert!(handle.read_range_bytes(i64::MAX as u64, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(i64::MAX as u64, 16)).unwrap().is_empty());
    assert!(handle.read_range_bytes(u64::MAX, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(u64::MAX, 16)).unwrap().is_empty());

    // 5. len == 0 returns empty Vec at start, middle, and past EOF.
    assert!(handle.read_range_bytes(0, 0).unwrap().is_empty());
    assert!(handle.read_range_bytes(7, 0).unwrap().is_empty());
    assert!(handle.read_range_bytes(eof + 99, 0).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(7, 0)).unwrap().is_empty());

    // 6. Saturating end arithmetic (huge len does not overflow or OOM).
    assert_eq!(handle.read_range_bytes(tail_offset, usize::MAX).unwrap(), &expected[expected.len() - 6..]);

    // 7. Multi-chunk sequential streaming (non-divisor chunk size) matches whole-file read().
    let mut streamed = Vec::new();
    let mut offset = 0u64;
    loop {
        let chunk = rune_core::task::block_on(handle.read_range(offset, 17)).unwrap();
        if chunk.is_empty() {
            break;
        }
        assert!(chunk.len() <= 17);
        offset = offset.saturating_add(chunk.len() as u64);
        streamed.extend_from_slice(&chunk);
    }
    assert_eq!(streamed, rune_core::task::block_on(handle.read()).unwrap());
    assert_eq!(streamed, expected);
}

#[test]
fn ranged_reads_and_chunked_streaming_work_across_path_memory_and_default_provider() {
    let payload: Vec<u8> = (0u32..257).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();

    // Path-backed handle.
    let path = temp_path("ranged");
    let path_handle = FileHandle::from_path(&path);
    path_handle.write_bytes(&payload).unwrap();
    assert_ranged_reads(&path_handle, &payload);

    // Empty file edge cases on path handle.
    path_handle.write_bytes(&[]).unwrap();
    assert!(path_handle.read_range_bytes(0, 16).unwrap().is_empty());
    assert!(path_handle.read_range_bytes(10, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(path_handle.read_range(0, 0)).unwrap().is_empty());
    std::fs::remove_file(&path).ok();

    // In-memory handle.
    let mem_handle = FileHandle::from_bytes("blob.bin", payload.clone());
    assert_ranged_reads(&mem_handle, &payload);

    // Custom provider using default FileHandleProvider::read_range (reader + skip + take).
    let default_prov = FileHandle::from_provider("stream.bin", ReadOnlyDocProvider(payload.clone()));
    assert_ranged_reads(&default_prov, &payload);
}

#[test]
fn provider_read_range_override_is_used_without_opening_full_reader() {
    struct RangedOnlyProvider {
        data: Vec<u8>,
        reader_calls: Arc<std::sync::atomic::AtomicUsize>,
        range_calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl FileHandleProvider for RangedOnlyProvider {
        fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
            self.reader_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(io::Cursor::new(self.data.clone())))
        }

        fn read_range(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
            self.range_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let Ok(start) = usize::try_from(offset) else {
                return Ok(Vec::new());
            };
            if start >= self.data.len() || len == 0 {
                return Ok(Vec::new());
            }
            let end = start.saturating_add(len).min(self.data.len());
            Ok(self.data[start..end].to_vec())
        }
    }

    let reader_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let range_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handle = FileHandle::from_provider(
        "random.bin",
        RangedOnlyProvider {
            data: b"0123456789abcdef".to_vec(),
            reader_calls: Arc::clone(&reader_calls),
            range_calls: Arc::clone(&range_calls),
        },
    );

    assert_eq!(handle.read_range_bytes(4, 6).unwrap(), b"456789");
    assert_eq!(rune_core::task::block_on(handle.read_range(10, 100)).unwrap(), b"abcdef");
    assert_eq!(range_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(reader_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[test]
fn web_slice_bounds_enforces_js_safe_integer_range() {
    let max = handle::MAX_JS_SAFE_INT;
    assert_eq!(handle::web_slice_bounds(0, 0).unwrap(), (0.0, 0.0));
    assert_eq!(handle::web_slice_bounds(12, 34).unwrap(), (12.0, 46.0));
    assert_eq!(handle::web_slice_bounds(max, 0).unwrap(), (max as f64, max as f64));
    assert_eq!(
        handle::web_slice_bounds(max - 16, 16).unwrap(),
        ((max - 16) as f64, max as f64)
    );

    let err_offset = handle::web_slice_bounds(max + 1, 1).unwrap_err();
    assert_eq!(err_offset.kind(), io::ErrorKind::InvalidInput);

    let err_end = handle::web_slice_bounds(max - 4, 8).unwrap_err();
    assert_eq!(err_end.kind(), io::ErrorKind::InvalidInput);

    let err_u64_max = handle::web_slice_bounds(u64::MAX, 1).unwrap_err();
    assert_eq!(err_u64_max.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn path_handle_read_range_at_i64_max_on_short_file_returns_empty() {
    let path = temp_path("i64-max");
    let handle = FileHandle::from_path(&path);
    handle.write_bytes(b"short").unwrap();

    assert!(handle.read_range_bytes(i64::MAX as u64, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(i64::MAX as u64, 16)).unwrap().is_empty());

    std::fs::remove_file(&path).ok();
}

#[test]
fn path_handle_zero_len_file_reads_empty_at_all_offsets() {
    let path = temp_path("zero-len");
    let handle = FileHandle::from_path(&path);
    handle.write_bytes(&[]).unwrap();

    // `st_size == 0` is treated as unknown length (preserving multi-chunk reads on Linux
    // `/proc/self/status` pseudo-files); on a truly empty regular file, `seek` + `read`
    // cleanly yields empty at both offset 0 and positive offsets.
    assert!(handle.read_range_bytes(0, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(0, 16)).unwrap().is_empty());
    assert!(handle.read_range_bytes(1, 16).unwrap().is_empty());
    assert!(handle.read_range_bytes(16, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(16, 16)).unwrap().is_empty());

    // `offset >= i64::MAX` short-circuits before seeking to avoid `EINVAL` on filesystems like ext4.
    assert!(handle.read_range_bytes(i64::MAX as u64, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(i64::MAX as u64, 16)).unwrap().is_empty());
    assert!(handle.read_range_bytes(u64::MAX, 16).unwrap().is_empty());

    std::fs::remove_file(&path).ok();
}

#[cfg(target_os = "linux")]
#[test]
fn proc_self_status_supports_multi_chunk_reads_and_short_circuits_i64_max() {
    let path = Path::new("/proc/self/status");
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    assert!(meta.is_file());
    assert_eq!(meta.len(), 0);

    let handle = FileHandle::from_path(path);
    let full = rune_core::task::block_on(handle.read()).unwrap();
    assert!(full.len() >= 32);

    // `st_size == 0` must be treated as unknown length so both chunk 1 (`offset = 0`) and
    // chunk 2 (`offset = 16`) read cleanly on procfs pseudo-files and match `read()`.
    let chunk1 = handle.read_range_bytes(0, 16).unwrap();
    let chunk2 = handle.read_range_bytes(16, 16).unwrap();
    assert_eq!(chunk1, &full[..16]);
    assert_eq!(chunk2, &full[16..32]);

    let async_chunk1 = rune_core::task::block_on(handle.read_range(0, 16)).unwrap();
    let async_chunk2 = rune_core::task::block_on(handle.read_range(16, 16)).unwrap();
    assert_eq!(async_chunk1, &full[..16]);
    assert_eq!(async_chunk2, &full[16..32]);

    // `offset >= i64::MAX` still short-circuits before seeking (`EINVAL`).
    assert!(handle.read_range_bytes(i64::MAX as u64, 16).unwrap().is_empty());
    assert!(rune_core::task::block_on(handle.read_range(i64::MAX as u64, 16)).unwrap().is_empty());
    assert!(handle.read_range_bytes(u64::MAX, 16).unwrap().is_empty());
}

#[test]
fn web_slice_bounds_rejects_len_above_isize_max() {
    let err_over_isize = handle::web_slice_bounds(0, (isize::MAX as usize) + 1).unwrap_err();
    assert_eq!(err_over_isize.kind(), io::ErrorKind::InvalidInput);
    assert!(err_over_isize.to_string().contains("isize::MAX"));

    let err_usize_max = handle::web_slice_bounds(0, usize::MAX).unwrap_err();
    assert_eq!(err_usize_max.kind(), io::ErrorKind::InvalidInput);
    assert!(err_usize_max.to_string().contains("isize::MAX"));
}
