//! Bounded newline-delimited JSON-RPC 2.0 `stdin`/`stdout` transport for
//! `--inspect-socket stdin` / `RUNE_INSPECT_SOCKET=stdin`.
//!
//! Strictly local to the parent process's stdio pipes and gated by `dev_tooling_enabled()`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use super::transport::{IncomingRequest, serve_client};

/// Guard for the single-client `stdin`/`stdout` inspector reader thread.
#[doc(hidden)] pub struct StdinGuard {
    stopped: Arc<AtomicBool>,
}

/// Starts reading bounded JSON-RPC lines from `std::io::stdin()` and writing replies to
/// `std::io::stdout()`.
#[cfg_attr(target_os = "android", allow(dead_code))]
#[doc(hidden)] pub fn start(
    req_tx: mpsc::SyncSender<IncomingRequest>,
    wake: crate::runtime::Waker,
    idle_disconnect: Arc<AtomicBool>,
    global_inflight: Arc<AtomicUsize>,
) -> Result<StdinGuard, String> {
    let stopped = Arc::new(AtomicBool::new(false));
    let worker_stopped = Arc::clone(&stopped);
    std::thread::Builder::new()
        .name("rune-inspect-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            serve_client(stdin, stdout, worker_stopped, req_tx, wake, global_inflight);
            idle_disconnect.store(true, Ordering::Release);
        })
        .map_err(|err| format!("failed to start inspect stdin thread: {err}"))?;
    Ok(StdinGuard { stopped })
}

impl StdinGuard {
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

impl Drop for StdinGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}
