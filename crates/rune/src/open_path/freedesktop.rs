use std::path::Path;

#[cfg(all(target_os = "linux", feature = "dbus"))]
use super::file_uri_from_bytes;
use super::{OpenPathError, OpenWithRequest, PathAction, PathRequest, resolve_path, reveal_fallback_target, spawn_application, xdg_open_arg};

#[cfg(all(target_os = "linux", feature = "dbus"))]
pub(super) fn dispatch_native(request: PathRequest) -> Result<(), OpenPathError> {
    crate::platform::portal::spawn(move || run_linux_portal(request))
        .map_err(OpenPathError::Failed)
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
async fn run_linux_portal(request: PathRequest) {
    use std::os::unix::ffi::OsStrExt;
    use std::time::Duration;
    use zbus::Connection;

    const RPC_TIMEOUT: Duration = Duration::from_secs(30);
    let verb = request.action.verb();
    let resolved = resolve_path(&request.path);
    let display = resolved.display().to_string();

    let conn = crate::platform::portal::timeout(RPC_TIMEOUT, Connection::session())
        .await
        .and_then(Result::ok);

    match request.action {
        PathAction::Open => {
            if let Some(conn) = conn {
                crate::platform::portal::register_app_id(&conn).await;
                match Box::pin(open_uri_portal(&conn, &resolved, "OpenFile", RPC_TIMEOUT)).await {
                    PortalStep::Done => { conn.close().await.ok(); return; }
                    PortalStep::Failed(msg) => {
                        conn.close().await.ok();
                        eprintln!("rune: {verb}({display}): {msg}");
                        return;
                    }
                    PortalStep::Fallback => { conn.close().await.ok(); }
                }
            }
            if let Err(e) = spawn_xdg_open(&resolved) {
                eprintln!("rune: {verb}({display}): {e}");
            }
        }
        PathAction::Reveal => {
            if let Some(conn) = conn {
                if let Some(uri) = file_uri_from_bytes(resolved.as_os_str().as_bytes()) {
                    let uris = [uri.as_str()];
                    let showed = crate::platform::portal::timeout(
                        RPC_TIMEOUT,
                        conn.call_method(
                            Some("org.freedesktop.FileManager1"),
                            "/org/freedesktop/FileManager1",
                            Some("org.freedesktop.FileManager1"),
                            "ShowItems",
                            &(&uris[..], ""),
                        ),
                    )
                    .await;
                    if matches!(showed, Some(Ok(_))) {
                        conn.close().await.ok();
                        return;
                    }
                }
                crate::platform::portal::register_app_id(&conn).await;
                match Box::pin(open_uri_portal(&conn, &resolved, "OpenDirectory", RPC_TIMEOUT)).await {
                    PortalStep::Done => { conn.close().await.ok(); return; }
                    PortalStep::Failed(msg) => {
                        conn.close().await.ok();
                        eprintln!("rune: {verb}({display}): {msg}");
                        return;
                    }
                    PortalStep::Fallback => { conn.close().await.ok(); }
                }
            }
            let target = reveal_fallback_target(&resolved);
            if let Err(e) = spawn_xdg_open(&target) {
                eprintln!("rune: {verb}({display}): {e}");
            }
        }
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
enum PortalStep {
    Done,
    Fallback,
    Failed(String),
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
async fn open_uri_portal(
    conn: &zbus::Connection,
    path: &Path,
    method: &str,
    rpc_timeout: std::time::Duration,
) -> PortalStep {
    use std::collections::HashMap;
    use zbus::{Proxy, zvariant::{Fd, Value}};
    use crate::platform::portal::{self, DEST, PATH, RequestError, RequestTimeouts};

    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return PortalStep::Failed(e.to_string()),
        Err(_) => return PortalStep::Fallback,
    };
    let proxy = match portal::timeout(
        rpc_timeout,
        Proxy::new(conn, DEST, PATH, "org.freedesktop.portal.OpenURI"),
    )
    .await
    {
        Some(Ok(proxy)) => proxy,
        Some(Err(e)) if portal::is_unavailable(&e) => return PortalStep::Fallback,
        Some(Err(e)) => return PortalStep::Failed(e.to_string()),
        None => return PortalStep::Fallback,
    };
    let token = portal::next_token("open_path");
    let options = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    let fd = Fd::from(&file);
    let body = ("", fd, options);
    match portal::request(
        conn,
        &proxy,
        &token,
        method,
        &body,
        RequestTimeouts { rpc: rpc_timeout, response: None },
        std::future::pending::<()>(),
    )
    .await
    {
        // Status 0 = opened, 1 = user cancelled app chooser, 2 = ended otherwise.
        Ok((0..=2, _)) => PortalStep::Done,
        Ok((status, _)) => PortalStep::Failed(format!("OpenURI portal response {status}")),
        Err(RequestError::Unavailable) => PortalStep::Fallback,
        Err(RequestError::Dbus(e)) if portal::is_unavailable(&e) => PortalStep::Fallback,
        Err(RequestError::Dbus(e)) => PortalStep::Failed(e.to_string()),
        Err(RequestError::TimedOut) => PortalStep::Failed("OpenURI portal timed out".into()),
        Err(RequestError::Disconnected) => PortalStep::Failed("OpenURI portal disconnected".into()),
        Err(RequestError::Cancelled) => PortalStep::Done,
    }
}

#[cfg(not(all(target_os = "linux", feature = "dbus")))]
pub(super) fn dispatch_native(request: PathRequest) -> Result<(), OpenPathError> {
    use std::sync::{OnceLock, mpsc};
    static WORKER: OnceLock<Result<mpsc::Sender<PathRequest>, String>> = OnceLock::new();
    let tx = WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<PathRequest>();
            std::thread::Builder::new()
                .name("rune-open-path".into())
                .spawn(move || {
                    while let Ok(req) = rx.recv() {
                        let verb = req.action.verb();
                        let resolved = resolve_path(&req.path);
                        let target = match req.action {
                            PathAction::Open => resolved.clone(),
                            PathAction::Reveal => reveal_fallback_target(&resolved),
                        };
                        if let Err(e) = spawn_xdg_open(&target) {
                            eprintln!("rune: {verb}({}): {e}", resolved.display());
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(tx)
        })
        .as_ref()
        .map_err(|e| OpenPathError::Failed(e.clone()))?;
    tx.send(request).map_err(|_| OpenPathError::Failed("open_path worker stopped".into()))
}

pub(super) fn dispatch_open_with_native(request: OpenWithRequest) -> Result<(), OpenPathError> {
    use std::sync::{OnceLock, mpsc};
    static WORKER: OnceLock<Result<mpsc::Sender<OpenWithRequest>, String>> = OnceLock::new();
    let tx = WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<OpenWithRequest>();
            std::thread::Builder::new()
                .name("rune-open-with".into())
                .spawn(move || {
                    while let Ok(req) = rx.recv() {
                        let app = req.application.display().to_string();
                        if let Err(e) = spawn_application(&req) {
                            eprintln!("rune: open_paths_with({app}): {e}");
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(tx)
        })
        .as_ref()
        .map_err(|e| OpenPathError::Failed(e.clone()))?;
    tx.send(request)
        .map_err(|_| OpenPathError::Failed("open_paths_with worker stopped".into()))
}

fn spawn_xdg_open(path: &Path) -> Result<(), OpenPathError> {
    let arg = xdg_open_arg(path);
    let mut child = std::process::Command::new("xdg-open")
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| OpenPathError::Failed(e.to_string()))?;
    // Reap the child so it does not linger as a zombie.
    std::thread::spawn(move || { child.wait().ok(); });
    Ok(())
}
