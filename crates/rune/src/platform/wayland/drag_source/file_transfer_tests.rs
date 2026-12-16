use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicUsize, Ordering};

use super::file_transfer::{
    Check, CheckEffect, CheckEvent, DEST, FD_BATCH_LIMIT, HOLD_AFTER_DROP, INTERFACE,
    MIME_PORTAL_FILETRANSFER, PATH, PROBE_DELAY, ProbeOutcome, RPC_TIMEOUT,
    paths_eligible_for_portal, step,
};
use super::mime::{
    MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST, offers_from_item_with_portal,
    offers_from_item_without_portal,
};
use crate::drag_out::DragItem;
use crate::platform::x11::drag_source::protocol::x11_offers_from_item;

fn abs_path(leaf: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(format!("C:\\tmp\\{leaf}"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(format!("/tmp/{leaf}"))
    }
}

#[test]
fn portal_constants_match_documents_portal_spec() {
    assert_eq!(DEST, "org.freedesktop.portal.Documents");
    assert_eq!(PATH, "/org/freedesktop/portal/documents");
    assert_eq!(INTERFACE, "org.freedesktop.portal.FileTransfer");
    assert_eq!(MIME_PORTAL_FILETRANSFER, "application/vnd.portal.filetransfer");
    assert_eq!(PROBE_DELAY, std::time::Duration::from_secs(2));
    assert_eq!(HOLD_AFTER_DROP, std::time::Duration::from_secs(10));
    assert_eq!(RPC_TIMEOUT, std::time::Duration::from_secs(2));
    assert_eq!(FD_BATCH_LIMIT, 16);
}

#[test]
fn check_state_machine_transitions_and_stale_guards() {
    let mut state = Check::default();
    assert_eq!(state, Check::Unchecked);
    assert!(!state.is_available());

    // Schedule starts attempt 1 and is idempotent while Checking.
    assert_eq!(
        step(&mut state, CheckEvent::Schedule),
        Some(CheckEffect::ScheduleProbe { attempt: 1 })
    );
    assert_eq!(state, Check::Checking { attempt: 1 });
    assert_eq!(step(&mut state, CheckEvent::Schedule), None);

    // Mismatched attempts are ignored; matching ProbeDue requests the RPC.
    assert_eq!(step(&mut state, CheckEvent::ProbeDue { attempt: 2 }), None);
    assert_eq!(
        step(&mut state, CheckEvent::ProbeDue { attempt: 1 }),
        Some(CheckEffect::RunProbe { attempt: 1 })
    );

    // Transient error returns to Unchecked so a future check can retry.
    assert_eq!(
        step(
            &mut state,
            CheckEvent::ProbeAnswered { attempt: 99, outcome: ProbeOutcome::Available }
        ),
        None
    );
    assert_eq!(state, Check::Checking { attempt: 1 });
    assert_eq!(
        step(
            &mut state,
            CheckEvent::ProbeAnswered { attempt: 1, outcome: ProbeOutcome::TransientError }
        ),
        None
    );
    assert_eq!(state, Check::Unchecked);
    assert!(!state.is_available());

    // Re-scheduling succeeds and confirms Available.
    assert_eq!(
        step(&mut state, CheckEvent::Schedule),
        Some(CheckEffect::ScheduleProbe { attempt: 1 })
    );
    assert_eq!(
        step(
            &mut state,
            CheckEvent::ProbeAnswered { attempt: 1, outcome: ProbeOutcome::Available }
        ),
        None
    );
    assert_eq!(state, Check::Available);
    assert!(state.is_available());
    assert_eq!(step(&mut state, CheckEvent::Schedule), None);

    // A live transfer failing with unavailable transitions Available -> Unavailable permanently.
    assert_eq!(step(&mut state, CheckEvent::TransferUnavailable), None);
    assert_eq!(state, Check::Unavailable);
    assert!(!state.is_available());
    assert_eq!(step(&mut state, CheckEvent::Schedule), None);

    // ProbeOutcome::Unavailable latches Unavailable permanently and rejects re-scheduling.
    let mut absent = Check::Unchecked;
    assert_eq!(
        step(&mut absent, CheckEvent::Schedule),
        Some(CheckEffect::ScheduleProbe { attempt: 1 })
    );
    assert_eq!(
        step(
            &mut absent,
            CheckEvent::ProbeAnswered { attempt: 1, outcome: ProbeOutcome::Unavailable }
        ),
        None
    );
    assert_eq!(absent, Check::Unavailable);
    assert!(!absent.is_available());
    assert_eq!(step(&mut absent, CheckEvent::Schedule), None);

    // TransferUnavailable while Checking ignores any late ProbeDue / ProbeAnswered.
    let mut racing = Check::Unchecked;
    assert_eq!(
        step(&mut racing, CheckEvent::Schedule),
        Some(CheckEffect::ScheduleProbe { attempt: 1 })
    );
    assert_eq!(step(&mut racing, CheckEvent::TransferUnavailable), None);
    assert_eq!(racing, Check::Unavailable);
    assert_eq!(step(&mut racing, CheckEvent::ProbeDue { attempt: 1 }), None);
    assert_eq!(
        step(
            &mut racing,
            CheckEvent::ProbeAnswered { attempt: 1, outcome: ProbeOutcome::Available }
        ),
        None
    );
    assert_eq!(racing, Check::Unavailable);
}

#[test]
fn paths_eligible_for_portal_enforces_overrides_absolute_utf8_and_no_nul() {
    let valid = [abs_path("a.txt"), abs_path("sub/b.pdf")];
    assert!(paths_eligible_for_portal(&valid, false, false, false));
    assert!(paths_eligible_for_portal(&[], true, false, false));
    assert!(paths_eligible_for_portal(&valid, true, false, false));

    // Empty selection (no files and no promises) is ineligible.
    assert!(!paths_eligible_for_portal(&[], false, false, false));

    // Explicit custom text/uri-list or custom portal MIME suppresses built-in portal offer.
    assert!(!paths_eligible_for_portal(&valid, false, true, false));
    assert!(!paths_eligible_for_portal(&valid, false, false, true));
    assert!(!paths_eligible_for_portal(&[], true, true, false));
    assert!(!paths_eligible_for_portal(&[], true, false, true));

    // Relative path (alone or mixed with valid paths) is rejected.
    assert!(!paths_eligible_for_portal(&[PathBuf::from("relative/a.txt")], false, false, false));
    assert!(!paths_eligible_for_portal(
        &[abs_path("good.txt"), PathBuf::from("relative/bad.txt")],
        false,
        false,
        false
    ));

    // Interior NUL is rejected.
    assert!(!paths_eligible_for_portal(&[abs_path("bad\0name.txt")], false, false, false));

    // Non-UTF-8 path is rejected.
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad_utf8 = PathBuf::from(OsStr::from_bytes(b"/tmp/bad\xff.txt"));
        assert!(!paths_eligible_for_portal(&[bad_utf8], false, false, false));
    }
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let bad_utf8 = PathBuf::from(OsString::from_wide(&[
            b'C' as u16,
            b':' as u16,
            b'\\' as u16,
            0xD800,
        ]));
        assert!(!paths_eligible_for_portal(&[bad_utf8], false, false, false));
    }
}

#[test]
fn portal_offer_ordering_suppression_and_x11_exclusion() {
    let item = DragItem::new()
        .file(abs_path("report.pdf"))
        .png(b"PNG".as_slice())
        .text("report")
        .data("application/x-custom", b"custom".as_slice());

    let with_portal = offers_from_item_with_portal(&item, true);
    let mimes: Vec<&str> = with_portal.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(
        mimes,
        vec![
            "application/x-custom",
            MIME_URI_LIST,
            MIME_PORTAL_FILETRANSFER,
            MIME_PNG,
            MIME_TEXT_UTF8,
            MIME_TEXT_PLAIN,
        ],
        "portal offer must sit immediately after text/uri-list and ahead of image/png and text/*"
    );
    assert!(with_portal[2].lazy.is_some(), "portal offer must be lazy");

    // Disabled portal omits application/vnd.portal.filetransfer.
    let without_portal = offers_from_item_without_portal(&item);
    assert!(!without_portal.iter().any(|o| o.mime == MIME_PORTAL_FILETRANSFER));

    // X11 never advertises application/vnd.portal.filetransfer.
    let x11_offers = x11_offers_from_item(&item);
    assert!(!x11_offers.iter().any(|o| o.mime == MIME_PORTAL_FILETRANSFER));

    // URL-only and plain-text-only drags never advertise portal filetransfer.
    let url_item = DragItem::new().url("https://example.com/file.pdf");
    assert!(
        !offers_from_item_with_portal(&url_item, true)
            .iter()
            .any(|o| o.mime == MIME_PORTAL_FILETRANSFER)
    );
    let text_item = DragItem::new().text("plain text");
    assert!(
        !offers_from_item_with_portal(&text_item, true)
            .iter()
            .any(|o| o.mime == MIME_PORTAL_FILETRANSFER)
    );

    // Custom text/uri-list suppresses portal offer.
    let custom_uri = DragItem::new()
        .file(abs_path("report.pdf"))
        .data(MIME_URI_LIST, "sftp://host/report.pdf\r\n");
    assert!(
        !offers_from_item_with_portal(&custom_uri, true)
            .iter()
            .any(|o| o.mime == MIME_PORTAL_FILETRANSFER)
    );

    // Explicit custom application/vnd.portal.filetransfer keeps custom bytes with zero duplicates.
    let custom_portal = DragItem::new()
        .file(abs_path("report.pdf"))
        .data(MIME_PORTAL_FILETRANSFER, "custom-key");
    let custom_portal_offers = offers_from_item_with_portal(&custom_portal, true);
    assert_eq!(
        custom_portal_offers.iter().filter(|o| o.mime == MIME_PORTAL_FILETRANSFER).count(),
        1
    );
    assert_eq!(custom_portal_offers[0].mime, MIME_PORTAL_FILETRANSFER);
    assert!(custom_portal_offers[0].lazy.is_none());
    assert_eq!(custom_portal_offers[0].bytes.as_ref(), b"custom-key");

    // X11 and offers_from_item_without_portal strip application/vnd.portal.filetransfer even when
    // the caller supplied it explicitly via DragItem::data.
    assert!(
        !offers_from_item_without_portal(&custom_portal)
            .iter()
            .any(|o| o.mime == MIME_PORTAL_FILETRANSFER)
    );
    assert!(
        !x11_offers_from_item(&custom_portal)
            .iter()
            .any(|o| o.mime == MIME_PORTAL_FILETRANSFER)
    );

    // Relative paths suppress portal offer.
    let rel_item = DragItem::new().file("relative/report.pdf");
    assert!(
        !offers_from_item_with_portal(&rel_item, true)
            .iter()
            .any(|o| o.mime == MIME_PORTAL_FILETRANSFER)
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn promised_file_writer_runs_at_most_once_across_uri_list_and_portal_offers() {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    let _bus_guard = super::file_transfer::TestBusGuard::unavailable();

    // Order 1: portal offer read first, then text/uri-list.
    let calls_first = Arc::new(AtomicUsize::new(0));
    let calls_first_c = Arc::clone(&calls_first);
    let item1 = DragItem::new()
        .promise_bytes("invoice.pdf", move || {
            calls_first_c.fetch_add(1, Ordering::SeqCst);
            Ok(b"%PDF-1.7".to_vec())
        })
        .png(b"PNG".as_slice())
        .text("invoice");

    let offers1 = offers_from_item_with_portal(&item1, true);
    let mimes1: Vec<&str> = offers1.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(
        mimes1,
        vec![MIME_URI_LIST, MIME_PORTAL_FILETRANSFER, MIME_PNG, MIME_TEXT_UTF8, MIME_TEXT_PLAIN]
    );
    assert_eq!(calls_first.load(Ordering::SeqCst), 0);

    // X11 omits portal offer for promised files too.
    assert!(!x11_offers_from_item(&item1).iter().any(|o| o.mime == MIME_PORTAL_FILETRANSFER));

    let _portal_res = offers1[1].to_payload().resolve();
    assert_eq!(calls_first.load(Ordering::SeqCst), 1);
    let uri_bytes = offers1[0].to_payload().resolve().expect("uri-list bytes");
    assert_eq!(calls_first.load(Ordering::SeqCst), 1, "shared staging must not re-run writer");
    let uri_str = std::str::from_utf8(&uri_bytes).expect("utf-8 uri-list");
    assert!(uri_str.starts_with("file://"));
    assert!(uri_str.contains("invoice.pdf"));

    // Order 2: text/uri-list read first, then portal offer.
    let calls_second = Arc::new(AtomicUsize::new(0));
    let calls_second_c = Arc::clone(&calls_second);
    let item2 = DragItem::new().promise_bytes("notes.txt", move || {
        calls_second_c.fetch_add(1, Ordering::SeqCst);
        Ok(b"hello".to_vec())
    });
    let offers2 = offers_from_item_with_portal(&item2, true);
    let uri2 = offers2[0].to_payload().resolve().expect("uri-list bytes");
    assert!(std::str::from_utf8(&uri2).unwrap().contains("notes.txt"));
    assert_eq!(calls_second.load(Ordering::SeqCst), 1);
    let _portal_res2 = offers2[1].to_payload().resolve();
    assert_eq!(calls_second.load(Ordering::SeqCst), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn incomplete_promise_staging_keeps_uri_list_but_refuses_portal_key() {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    let _bus_guard = super::file_transfer::TestBusGuard::unavailable();

    let ok_calls = Arc::new(AtomicUsize::new(0));
    let fail_calls = Arc::new(AtomicUsize::new(0));
    let ok_c = Arc::clone(&ok_calls);
    let fail_c = Arc::clone(&fail_calls);

    let item = DragItem::new()
        .promise_bytes("good.txt", move || {
            ok_c.fetch_add(1, Ordering::SeqCst);
            Ok(b"ok".to_vec())
        })
        .promise_bytes("broken.txt", move || {
            fail_c.fetch_add(1, Ordering::SeqCst);
            Err(std::io::Error::other("disk full"))
        });

    let offers = offers_from_item_with_portal(&item, true);
    assert_eq!(offers[0].mime, MIME_URI_LIST);
    assert_eq!(offers[1].mime, MIME_PORTAL_FILETRANSFER);

    // Portal offer refuses incomplete staging.
    assert!(
        offers[1].to_payload().resolve().is_none(),
        "portal offer must refuse when any promised file failed to stage"
    );
    // text/uri-list still resolves to the succeeded file without re-running writers.
    let uri_bytes = offers[0].to_payload().resolve().expect("partial uri-list preserved");
    let uri_str = std::str::from_utf8(&uri_bytes).expect("utf-8 uri-list");
    assert!(uri_str.contains("good.txt"));
    assert!(!uri_str.contains("broken.txt"));
    assert_eq!(ok_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fail_calls.load(Ordering::SeqCst), 1);
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
mod dbus_integration {
    use std::io::{BufRead, BufReader};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use std::os::fd::OwnedFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use rune_dbus::{
        CallContext, Connection, DbusDecode, Decoder, EncodedBody, Interface, MethodError,
        PollSource, VarDict, Wakeup, dbus_properties, fdo, poll_until,
    };

    use super::super::file_transfer::{
        Check, DEST, FD_BATCH_LIMIT, PATH, PortalSessionHold, ProbeOutcome, probe_version_at,
    };

    /// RAII private `dbus-daemon` launched with a minimal XML config (no
    /// `<standard_session_servicedirs/>` so host portals cannot auto-activate), killed and reaped
    /// on drop.
    struct PrivateBus {
        child: Child,
        address: String,
        _dir: TempDir,
    }

    impl PrivateBus {
        fn spawn() -> Option<Self> {
            let dir = TempDir::new("dbus-cfg");
            let sock_dir = dir.path.join("sock");
            std::fs::create_dir_all(&sock_dir).ok()?;
            let config_path = dir.path.join("session.conf");
            let config_xml = format!(
                concat!(
                    "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" ",
                    "\"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n",
                    "<busconfig>\n",
                    "  <type>session</type>\n",
                    "  <listen>unix:tmpdir={}</listen>\n",
                    "  <policy context=\"default\">\n",
                    "    <allow send_destination=\"*\" eavesdrop=\"true\"/>\n",
                    "    <allow eavesdrop=\"true\"/>\n",
                    "    <allow own=\"*\"/>\n",
                    "  </policy>\n",
                    "</busconfig>\n"
                ),
                sock_dir.display()
            );
            std::fs::write(&config_path, config_xml).ok()?;

            let mut child = match Command::new("dbus-daemon")
                .args(["--nofork", "--print-address=1"])
                .arg(format!("--config-file={}", config_path.display()))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
                Err(err) => panic!("failed to spawn dbus-daemon: {err}"),
            };

            let stdout = child.stdout.take()?;
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                child.kill().ok();
                child.wait().ok();
                return None;
            }
            let address = line.trim().to_owned();
            if address.is_empty() {
                child.kill().ok();
                child.wait().ok();
                return None;
            }
            Some(Self { child, address, _dir: dir })
        }

        fn address(&self) -> &str {
            &self.address
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            self.child.kill().ok();
            self.child.wait().ok();
        }
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let stamp = rune_core::time::system_now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir()
                .join(format!("rune-ft-test-{tag}-{}-{stamp}", std::process::id()));
            std::fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.path).ok();
        }
    }

    #[derive(Default)]
    struct RecordedCalls {
        start_count: usize,
        last_writeable: Option<bool>,
        last_autostop: Option<bool>,
        last_sender: Option<String>,
        batches: Vec<usize>,
        stopped_keys: Vec<String>,
        fail_batch_index: Option<usize>,
    }

    struct FakeFileTransfer {
        version: u32,
        log: Arc<Mutex<RecordedCalls>>,
    }

    impl Interface for FakeFileTransfer {
        fn name(&self) -> &'static str {
            "org.freedesktop.portal.FileTransfer"
        }

        dbus_properties!(
            self,
            get: {
                "version": "u" => Ok::<_, MethodError>(self.version),
            }
        );

        fn call(
            &self,
            ctx: &CallContext<'_>,
            member: &str,
            args: &mut Decoder<'_>,
        ) -> Result<EncodedBody, MethodError> {
            match member {
                "StartTransfer" => {
                    let options = VarDict::decode(args)?;
                    let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
                    log.start_count += 1;
                    log.last_writeable = options.get("writeable").and_then(|v| v.as_bool());
                    log.last_autostop = options.get("autostop").and_then(|v| v.as_bool());
                    log.last_sender = ctx.sender().map(str::to_owned);
                    let key = format!("transfer-key-{}", log.start_count);
                    Ok(EncodedBody::encode(&(key,))?)
                }
                "AddFiles" => {
                    let _key = String::decode(args)?;
                    let fds = Vec::<OwnedFd>::decode(args)?;
                    let _options = VarDict::decode(args)?;
                    let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
                    let idx = log.batches.len();
                    log.batches.push(fds.len());
                    if log.fail_batch_index == Some(idx) {
                        return Err(MethodError::failed("injected batch error"));
                    }
                    Ok(EncodedBody::empty())
                }
                "StopTransfer" => {
                    let key = String::decode(args)?;
                    let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
                    log.stopped_keys.push(key);
                    Ok(EncodedBody::empty())
                }
                _ => Err(MethodError::unknown_method(member)),
            }
        }
    }

    #[test]
    fn dbus_file_transfer_batches_caches_holds_and_refuses_cleanly() {
        let Some(bus) = PrivateBus::spawn() else {
            return;
        };

        let tmp = TempDir::new("dbus");
        let total_files = FD_BATCH_LIMIT + 4;
        let mut paths = Vec::with_capacity(total_files);
        for i in 0..(total_files - 1) {
            let p = tmp.path.join(format!("file-{i:02}.txt"));
            std::fs::write(&p, format!("payload-{i}")).expect("write test file");
            paths.push(p);
        }
        // Include a symlink to confirm O_PATH | O_CLOEXEC follows symlinks (no O_NOFOLLOW).
        let link_path = tmp.path.join("symlink-last.txt");
        std::os::unix::fs::symlink(&paths[0], &link_path).expect("create symlink");
        paths.push(link_path);

        // 1. Unowned DEST: probe reports Unavailable, and PortalSessionHold refuses cleanly while
        //    transitioning Check from Available -> Unavailable.
        let rpc = Duration::from_secs(2);
        let probe_unowned = probe_version_at(Some(bus.address()), rpc);
        assert_eq!(probe_unowned, ProbeOutcome::Unavailable);

        let unowned_check = Arc::new(Mutex::new(Check::Available));
        let unowned_hold = PortalSessionHold::new_for_test(
            bus.address().to_owned(),
            Duration::from_millis(200),
            rpc,
            Arc::clone(&unowned_check),
        );
        assert!(unowned_hold.key_for_paths(&paths[..1]).is_none());
        assert_eq!(*unowned_check.lock().unwrap(), Check::Unavailable);
        drop(unowned_hold);

        // Connection failure (unreachable bus address) also invalidates Check::Available.
        let unreachable_check = Arc::new(Mutex::new(Check::Available));
        let unreachable_hold = PortalSessionHold::new_for_test(
            "unix:path=/nonexistent/rune-portal-connect-fail".to_owned(),
            Duration::from_millis(100),
            rpc,
            Arc::clone(&unreachable_check),
        );
        assert!(unreachable_hold.key_for_paths(&paths[..1]).is_none());
        assert_eq!(*unreachable_check.lock().unwrap(), Check::Unavailable);
        drop(unreachable_hold);

        // 2. Stand up the in-process FakeFileTransfer portal on the private bus.
        let log = Arc::new(Mutex::new(RecordedCalls::default()));
        let server_conn = Connection::connect_address(bus.address(), rpc)
            .expect("connect fake FileTransfer portal");
        server_conn.serve_at(PATH, FakeFileTransfer { version: 1, log: Arc::clone(&log) });
        let reply = server_conn
            .request_name(DEST, fdo::REQUEST_NAME_DO_NOT_QUEUE, rpc)
            .expect("request fake FileTransfer bus name");
        assert_eq!(reply, fdo::REQUEST_NAME_REPLY_PRIMARY_OWNER);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_wake = Arc::new(Wakeup::new().expect("server wakeup"));
        let pump_conn = server_conn.clone();
        let pump_flag = Arc::clone(&stop_flag);
        let pump_wake = Arc::clone(&stop_wake);
        let server_thread = std::thread::spawn(move || {
            while !pump_flag.load(Ordering::Acquire) {
                let mut sources = [
                    PollSource::read(pump_conn.as_fd()),
                    PollSource::read(pump_wake.as_fd()),
                ];
                if poll_until(&mut sources, None).is_err() {
                    break;
                }
                if pump_flag.load(Ordering::Acquire) {
                    break;
                }
                if sources[0].is_readable() && pump_conn.pump_incoming().is_err() {
                    break;
                }
            }
        });

        let probe_ok = probe_version_at(Some(bus.address()), rpc);
        assert_eq!(probe_ok, ProbeOutcome::Available);

        // 3. >16 files batch into [16, 4], writeable == false, autostop == false, raw UTF-8 key
        //    cached across repeated reads, and connection stays live briefly after drop.
        let check = Arc::new(Mutex::new(Check::Available));
        let hold = PortalSessionHold::new_for_test(
            bus.address().to_owned(),
            Duration::from_millis(350),
            rpc,
            Arc::clone(&check),
        );
        let key1 = hold.key_for_paths(&paths).expect("portal transfer key");
        let key2 = hold.key_for_paths(&paths).expect("cached portal transfer key");
        assert_eq!(key1.as_ref(), b"transfer-key-1");
        assert_eq!(key1.as_ref(), key2.as_ref());
        assert!(!key1.contains(&0));
        assert!(!key1.contains(&b'\n'));

        let sender = {
            let guard = log.lock().unwrap();
            assert_eq!(guard.start_count, 1, "repeated reads must reuse cached transfer");
            assert_eq!(guard.last_writeable, Some(false));
            assert_eq!(guard.last_autostop, Some(false));
            assert_eq!(guard.batches, vec![FD_BATCH_LIMIT, 4]);
            assert!(guard.stopped_keys.is_empty());
            guard.last_sender.clone().expect("client unique sender name")
        };

        // Drop the hold: the D-Bus connection must remain live during hold_after_drop.
        drop(hold);
        let probe_conn = Connection::connect_address(bus.address(), rpc).expect("probe conn");
        let still_alive = probe_conn.name_has_owner(&sender, rpc).expect("name_has_owner");
        probe_conn.close();
        assert!(still_alive, "portal connection must remain live immediately after hold drops");
        assert!(log.lock().unwrap().stopped_keys.is_empty());

        // Wait for hold_after_drop to fire StopTransfer and close the connection cleanly.
        let deadline = rune_core::time::now() + Duration::from_secs(4);
        while rune_core::time::now() < deadline {
            if !log.lock().unwrap().stopped_keys.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(log.lock().unwrap().stopped_keys, vec!["transfer-key-1".to_owned()]);

        // 4. Missing file in selection aborts atomically before StartTransfer.
        let with_missing = vec![paths[0].clone(), tmp.path.join("does-not-exist.txt")];
        let missing_hold = PortalSessionHold::new_for_test(
            bus.address().to_owned(),
            Duration::from_millis(100),
            rpc,
            Arc::clone(&check),
        );
        assert!(missing_hold.key_for_paths(&with_missing).is_none());
        assert_eq!(log.lock().unwrap().start_count, 1, "missing path must abort before StartTransfer");

        // 5. Batch failure on the 2nd AddFiles batch calls StopTransfer and returns None.
        {
            let mut guard = log.lock().unwrap();
            guard.batches.clear();
            guard.stopped_keys.clear();
            guard.fail_batch_index = Some(1);
        }
        let fail_hold = PortalSessionHold::new_for_test(
            bus.address().to_owned(),
            Duration::from_millis(100),
            rpc,
            Arc::clone(&check),
        );
        assert!(fail_hold.key_for_paths(&paths).is_none());
        assert_eq!(log.lock().unwrap().stopped_keys, vec!["transfer-key-2".to_owned()]);
        assert_eq!(*check.lock().unwrap(), Check::Available, "generic Failed error keeps portal available");

        stop_flag.store(true, Ordering::Release);
        stop_wake.wake();
        server_thread.join().ok();
        server_conn.close();
    }
}