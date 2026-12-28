//! Production `LaunchDaemon` entry point wiring [`HelperService`] to the public `libxpc` Mach
//! service listener.

#![allow(unsafe_code)]

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rune_update::privileged::xpc::{XpcServerHandler, run_mach_service_listener};
use rune_update::privileged::{HelperError, Reply, Request};

use crate::HelperConfig;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use crate::paths::{OwnerPolicy, check_root_dir_mode, derive_dest_from_exe, validate_dest_security};
use crate::proc_scan::{LiveProcessInspector, self_exe_path};
use crate::service::{CallerInfo, HelperService};
use crate::verify::LiveBundleVerifier;

const SYSTEM_APP_SUPPORT: &str = "/Library/Application Support";

struct DaemonHandler {
    svc: Mutex<HelperService<LiveBundleVerifier, LiveProcessInspector>>,
}

impl XpcServerHandler for DaemonHandler {
    fn on_connect(&self) -> Option<u64> {
        self.svc.lock().ok()?.on_connect()
    }

    fn on_request(
        &self,
        conn_id: u64,
        euid: u32,
        pid: i32,
        req: Request,
        archive_fd: Option<OwnedFd>,
    ) -> Reply {
        let Ok(mut svc) = self.svc.lock() else {
            return Reply::Error(HelperError::internal("helper service mutex poisoned"));
        };
        svc.handle_request(CallerInfo { conn_id, euid, pid }, req, archive_fd)
    }

    fn on_disconnect(&self, conn_id: u64) {
        if let Ok(mut svc) = self.svc.lock() {
            svc.on_disconnect(conn_id);
        }
    }

    fn on_tick(&self) -> bool {
        self.svc.lock().map(|mut s| s.on_tick()).unwrap_or(false)
    }
}

/// Starts the privileged updater `LaunchDaemon` for `config`.
///
/// Fails closed before opening any XPC listener if:
/// - the process is not running as `root` (`geteuid() != 0`),
/// - `config` fails validation (non-`DeveloperId` policy, disabled Gatekeeper in production, or
///   invalid identifiers/limits/timeouts),
/// - the helper's own executable path (`proc_pidpath(getpid())`) does not match
///   `<dest>.app/<config.bundle_program>`, or
/// - `dest` or any ancestor directory is a symlink, translocated, read-only, or writable by
///   non-root/non-admin users.
///
/// Never returns on success (enters `dispatch_main()` and exits `0` once idle).
pub fn run_daemon(config: HelperConfig) -> Result<(), HelperError> {
    // SAFETY: `geteuid()` always succeeds and takes no arguments.
    if unsafe { libc::geteuid() } != 0 {
        return Err(HelperError::unauthorized(
            "privileged updater helper must run as root (euid 0)",
        ));
    }
    // Validate config before touching the filesystem.
    let _ = config.validate_and_resolve()?;

    let exe = self_exe_path()?;
    let dest_path = derive_dest_from_exe(&exe, &config.bundle_program)?;
    let dest = validate_dest_security(&dest_path, OwnerPolicy::RootOnly)?;
    for ancestor in ["/Library", SYSTEM_APP_SUPPORT] {
        let p = Path::new(ancestor);
        let meta = std::fs::symlink_metadata(p)
            .map_err(|e| HelperError::io(format!("lstat {ancestor}: {e}")))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(HelperError::unauthorized(format!(
                "{ancestor} must be a real directory"
            )));
        }
        check_root_dir_mode(p, meta.uid(), meta.gid(), meta.mode())?;
    }
    let state_dir = PathBuf::from(SYSTEM_APP_SUPPORT).join(&config.helper_identifier);

    let service_name = config.helper_identifier.clone();
    let tick_interval = config.timeouts.tick_interval;
    let svc = HelperService::new(
        config,
        dest,
        state_dir,
        OwnerPolicy::RootOnly,
        LiveBundleVerifier,
        LiveProcessInspector,
    )?;
    let peer_req = svc.peer_requirement().to_owned();
    let handler = Arc::new(DaemonHandler {
        svc: Mutex::new(svc),
    });
    run_mach_service_listener(&service_name, &peer_req, tick_interval, handler)
}
