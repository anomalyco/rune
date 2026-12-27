//! Linux native printing via the XDG Desktop Portal (`org.freedesktop.portal.Print`:
//! `PreparePrint` + `Print` passing a PDF file descriptor over `rune-dbus` when the `dbus`
//! feature is enabled) with clean `lp` / `lpr` CLI fallback.
//!
//! Pure display checks, portal settings/page-setup builders, response classifiers, and
//! `lp` / `lpr` argument builders live outside `#[cfg(target_os = "linux")]` so they compile
//! and run in unit tests on every platform.

use super::{PageOrientation, PaperSize, PrintOptions};
#[cfg(any(test, feature = "test-hooks", feature = "dbus"))]
#[allow(unused_imports)] use super::{PrintError, PrintOutcome};

/// Points-to-millimeters conversion factor (`25.4 mm / 72 pt`).
#[cfg(any(test, feature = "test-hooks", feature = "dbus"))]
#[doc(hidden)] pub const PT_TO_MM: f64 = 25.4 / 72.0;

/// Returns `true` when a graphical Linux session (`DISPLAY` or `WAYLAND_DISPLAY`) is set.
#[doc(hidden)] pub fn has_display_env(display: Option<&str>, wayland_display: Option<&str>) -> bool {
    display.is_some_and(|v| !v.is_empty()) || wayland_display.is_some_and(|v| !v.is_empty())
}

/// Maps [`PaperSize`] to a CUPS / PPD media name.
#[doc(hidden)] pub fn paper_ppd_name(paper: PaperSize) -> String {
    match paper {
        PaperSize::Letter => "Letter".to_owned(),
        PaperSize::A4 => "A4".to_owned(),
        PaperSize::Legal => "Legal".to_owned(),
        PaperSize::Custom { .. } => {
            let (w, h) = paper.portrait_points();
            format!("Custom.{}x{}pt", w.round() as u32, h.round() as u32)
        }
    }
}

/// Orientation string expected by `org.freedesktop.portal.Print` (GTK PrintSettings / PageSetup).
#[cfg(any(test, feature = "test-hooks", feature = "dbus"))]
#[doc(hidden)] pub fn orientation_str(orientation: PageOrientation) -> &'static str {
    match orientation {
        PageOrientation::Portrait => "portrait",
        PageOrientation::Landscape => "landscape",
    }
}

/// Key-value string entries for `org.freedesktop.portal.Print.PreparePrint`'s `settings` dict.
#[cfg(any(test, feature = "test-hooks", feature = "dbus"))]
#[doc(hidden)] pub fn portal_print_settings(options: &PrintOptions) -> Vec<(&'static str, String)> {
    vec![
        ("orientation", orientation_str(options.page_orientation()).to_owned()),
        ("n-copies", options.copy_count().to_string()),
    ]
}

/// Page setup values (millimeters + PPD name + orientation) for
/// `org.freedesktop.portal.Print.PreparePrint`'s `page_setup` dict.
#[cfg(any(test, feature = "test-hooks", feature = "dbus"))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct PortalPageSetup {
    pub ppd_name: String,
    pub orientation: &'static str,
    pub width_mm: f64,
    pub height_mm: f64,
    pub margin_top_mm: f64,
    pub margin_bottom_mm: f64,
    pub margin_left_mm: f64,
    pub margin_right_mm: f64,
}

#[cfg(any(test, feature = "test-hooks", feature = "dbus"))]
impl PortalPageSetup {
    #[doc(hidden)] pub fn from_options(options: &PrintOptions) -> Self {
        let (short, long) = options.page_paper_size().portrait_points();
        let (eff_w, eff_h) = options.effective_page_points();
        let m = options.page_margins().clamped(eff_w, eff_h);
        Self {
            ppd_name: paper_ppd_name(options.page_paper_size()),
            orientation: orientation_str(options.page_orientation()),
            width_mm: f64::from(short) * PT_TO_MM,
            height_mm: f64::from(long) * PT_TO_MM,
            margin_top_mm: f64::from(m.top_pt()) * PT_TO_MM,
            margin_bottom_mm: f64::from(m.bottom_pt()) * PT_TO_MM,
            margin_left_mm: f64::from(m.left_pt()) * PT_TO_MM,
            margin_right_mm: f64::from(m.right_pt()) * PT_TO_MM,
        }
    }
}

/// Classifies an XDG portal `Request::Response` numeric status code.
#[cfg(any(test, feature = "test-hooks", feature = "dbus"))]
#[doc(hidden)] pub fn classify_portal_response(code: u32) -> Result<PrintOutcome, PrintError> {
    match code {
        0 => Ok(PrintOutcome::Submitted),
        1 => Ok(PrintOutcome::Cancelled),
        other => Err(PrintError::Failed(format!("XDG Print portal failed with status {other}"))),
    }
}

/// Builds command-line arguments for CUPS `lp`.
#[doc(hidden)] pub fn build_lp_args(options: &PrintOptions, pdf_path: &str) -> Vec<String> {
    let mut args = vec![
        "-t".to_owned(),
        options.job_name_str().to_owned(),
        "-n".to_owned(),
        options.copy_count().to_string(),
        "-o".to_owned(),
        format!("media={}", paper_ppd_name(options.page_paper_size())),
    ];
    if options.page_orientation() == PageOrientation::Landscape {
        args.push("-o".to_owned());
        args.push("landscape".to_owned());
    }
    args.push("--".to_owned());
    args.push(pdf_path.to_owned());
    args
}

/// Builds command-line arguments for BSD/CUPS `lpr`.
#[doc(hidden)] pub fn build_lpr_args(options: &PrintOptions, pdf_path: &str) -> Vec<String> {
    let mut args = vec![
        "-T".to_owned(),
        options.job_name_str().to_owned(),
        "-#".to_owned(),
        options.copy_count().to_string(),
    ];
    if options.page_orientation() == PageOrientation::Landscape {
        args.push("-o".to_owned());
        args.push("landscape".to_owned());
    }
    args.push("--".to_owned());
    args.push(pdf_path.to_owned());
    args
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod live {
    use std::fs::{File, OpenOptions};
    use std::io::{ErrorKind, Seek, SeekFrom, Write};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{build_lp_args, build_lpr_args, has_display_env};
    use crate::open_url::instance::linux::{
        ensure_own_private_dir, is_own_private_dir, own_temp_dir_in,
    };
    use crate::print::{
        PreparedSource, PrintError, PrintOptions, PrintOutcome, PrintResult, pdf, random_hex_128,
    };

    fn has_display() -> bool {
        static HAS_DISPLAY: OnceLock<bool> = OnceLock::new();
        *HAS_DISPLAY.get_or_init(|| {
            let display = rune_core::env::var("DISPLAY");
            let wayland = rune_core::env::var("WAYLAND_DISPLAY");
            has_display_env(display.as_deref(), wayland.as_deref())
        })
    }

    fn path_dirs() -> &'static [PathBuf] {
        static DIRS: OnceLock<Box<[PathBuf]>> = OnceLock::new();
        DIRS.get_or_init(|| {
            rune_core::env::var("PATH")
                .map(|path| std::env::split_paths(&path).collect::<Vec<_>>().into_boxed_slice())
                .unwrap_or_default()
        })
    }

    fn program_in_path(name: &str) -> bool {
        path_dirs().iter().any(|dir| {
            let candidate = dir.join(name);
            is_executable(&candidate)
        })
    }

    fn is_executable(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
    }

    const MAX_TEMP_ATTEMPTS: usize = 64;

    /// Resolves or creates a private (`0o700`, owned by this user) print directory under `base`,
    /// reusing [`own_temp_dir_in`] (`<base>/rune-print-<uid>`). If an unsafe entry already
    /// occupies that path (for example a symlink or directory owned by another user or with
    /// group/world permissions), allocates an unpredictable `0o700` sibling directory marked
    /// ephemeral (`owns_dir = true`) so `TempPdfFile` removes it on drop.
    fn resolve_print_dir_in(base: &Path) -> Result<(PathBuf, bool), PrintError> {
        use std::os::unix::fs::DirBuilderExt;

        if let Some(primary) = own_temp_dir_in(base, "rune-print") {
            return Ok((primary, false));
        }

        for _ in 0..MAX_TEMP_ATTEMPTS {
            let token = random_hex_128().map_err(|e| {
                PrintError::Failed(format!("failed to generate temporary print directory name: {e}"))
            })?;
            let candidate = base.join(format!("rune-print-{token}"));
            match std::fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => {
                    if is_own_private_dir(&candidate) {
                        return Ok((candidate, true));
                    }
                    std::fs::remove_dir(&candidate).ok();
                    return Err(PrintError::Failed(
                        "created temporary print directory did not retain mode 0700".into(),
                    ));
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(PrintError::Failed(format!(
                        "failed to create temporary print directory: {e}"
                    )));
                }
            }
        }
        Err(PrintError::Failed(
            "could not allocate private temporary print directory".into(),
        ))
    }

    fn private_print_dir() -> Result<(PathBuf, bool), PrintError> {
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute() && is_own_private_dir(d))
        {
            let sub = xdg.join("rune-print");
            if ensure_own_private_dir(&sub) {
                return Ok((sub, false));
            }
        }
        resolve_print_dir_in(&std::env::temp_dir())
    }

    fn next_random_pdf_name() -> Result<String, PrintError> {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let token = random_hex_128().map_err(|e| {
            PrintError::Failed(format!("failed to generate temporary print PDF name: {e}"))
        })?;
        Ok(format!("rune-print-{pid}-{seq}-{token}.pdf"))
    }

    pub(super) struct TempPdfFile {
        pub(super) path: PathBuf,
        #[cfg_attr(not(any(feature = "dbus", test)), allow(dead_code))]
        pub(super) file: File,
        ephemeral_dir: Option<PathBuf>,
    }

    impl TempPdfFile {
        pub(super) fn create(bytes: &[u8]) -> Result<Self, PrintError> {
            let (dir, owns_dir) = private_print_dir()?;
            Self::create_in_resolved_dir(dir, owns_dir, bytes, next_random_pdf_name)
        }

        #[cfg(test)]
        pub(super) fn create_in_base(base: &Path, bytes: &[u8]) -> Result<Self, PrintError> {
            let (dir, owns_dir) = resolve_print_dir_in(base)?;
            Self::create_in_resolved_dir(dir, owns_dir, bytes, next_random_pdf_name)
        }

        pub(super) fn create_in_resolved_dir(
            dir: PathBuf,
            owns_dir: bool,
            bytes: &[u8],
            mut next_name: impl FnMut() -> Result<String, PrintError>,
        ) -> Result<Self, PrintError> {
            use std::os::unix::fs::OpenOptionsExt;

            let ephemeral_dir = owns_dir.then(|| dir.clone());
            let mut opened = None;
            for _ in 0..MAX_TEMP_ATTEMPTS {
                let name = match next_name() {
                    Ok(name) => name,
                    Err(e) => {
                        if let Some(ref d) = ephemeral_dir {
                            std::fs::remove_dir(d).ok();
                        }
                        return Err(e);
                    }
                };
                let path = dir.join(name);
                match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&path)
                {
                    Ok(file) => {
                        opened = Some((path, file));
                        break;
                    }
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(e) => {
                        if let Some(ref d) = ephemeral_dir {
                            std::fs::remove_dir(d).ok();
                        }
                        return Err(PrintError::Failed(format!(
                            "failed to create temporary print PDF: {e}"
                        )));
                    }
                }
            }
            let Some((path, mut file)) = opened else {
                if let Some(ref d) = ephemeral_dir {
                    std::fs::remove_dir(d).ok();
                }
                return Err(PrintError::Failed(
                    "failed to allocate unique temporary print PDF".into(),
                ));
            };
            if let Err(e) = file
                .write_all(bytes)
                .and_then(|()| file.flush())
                .and_then(|()| file.seek(SeekFrom::Start(0)))
            {
                drop(file);
                std::fs::remove_file(&path).ok();
                if let Some(ref d) = ephemeral_dir {
                    std::fs::remove_dir(d).ok();
                }
                return Err(PrintError::Failed(format!(
                    "failed to write temporary print PDF: {e}"
                )));
            }
            Ok(Self { path, file, ephemeral_dir })
        }
    }

    impl Drop for TempPdfFile {
        fn drop(&mut self) {
            std::fs::remove_file(&self.path).ok();
            if let Some(ref dir) = self.ephemeral_dir {
                std::fs::remove_dir(dir).ok();
            }
        }
    }

    #[cfg(feature = "dbus")]
    #[doc(hidden)] pub mod portal {
        use std::collections::HashMap;
        use std::fs::File;
        use std::os::fd::AsFd;
        use std::time::Duration;

        use rune_dbus::{Connection, Value};

        use super::super::{PortalPageSetup, classify_portal_response, portal_print_settings};
        use crate::platform::portal::{self, RequestError, RequestTimeouts};
        use crate::print::{PrintError, PrintOptions, PrintOutcome};

        const INTERFACE: &str = "org.freedesktop.portal.Print";
        const RPC_TIMEOUT: Duration = Duration::from_secs(30);

        #[doc(hidden)] pub enum PortalAttempt {
            Done(Result<PrintOutcome, PrintError>),
            Fallback,
        }

        #[doc(hidden)] pub fn try_portal(file: &File, options: &PrintOptions) -> PortalAttempt {
            let Ok(conn) = Connection::session_timeout(RPC_TIMEOUT) else {
                return PortalAttempt::Fallback;
            };
            portal::register_app_id(&conn);

            let prepare_token = portal::next_token("prepare_print");
            let setting_pairs = portal_print_settings(options);
            let mut settings: HashMap<&str, Value> = HashMap::new();
            for (k, v) in &setting_pairs {
                settings.insert(*k, Value::from(v.as_str()));
            }

            let ps = PortalPageSetup::from_options(options);
            let page_setup: HashMap<&str, Value> = HashMap::from([
                ("PPDName", Value::from(ps.ppd_name.as_str())),
                ("Orientation", Value::from(ps.orientation)),
                ("Width", Value::from(ps.width_mm)),
                ("Height", Value::from(ps.height_mm)),
                ("MarginTop", Value::from(ps.margin_top_mm)),
                ("MarginBottom", Value::from(ps.margin_bottom_mm)),
                ("MarginLeft", Value::from(ps.margin_left_mm)),
                ("MarginRight", Value::from(ps.margin_right_mm)),
            ]);

            let prepare_opts: HashMap<&str, Value> = HashMap::from([
                ("handle_token", Value::from(prepare_token.as_str())),
                ("modal", Value::from(true)),
            ]);
            let prepare_body = (
                "",
                options.job_name_str(),
                settings,
                page_setup,
                prepare_opts,
            );

            let (prep_code, prep_results) = match portal::request(
                &conn,
                INTERFACE,
                &prepare_token,
                "PreparePrint",
                &prepare_body,
                RequestTimeouts { rpc: RPC_TIMEOUT, response: None },
                None,
            ) {
                Ok(pair) => pair,
                Err(RequestError::Unavailable) => {
                    conn.close();
                    return PortalAttempt::Fallback;
                }
                Err(RequestError::Dbus(e)) if portal::is_unavailable(&e) => {
                    conn.close();
                    return PortalAttempt::Fallback;
                }
                Err(RequestError::Dbus(e)) => {
                    conn.close();
                    return PortalAttempt::Done(Err(PrintError::Failed(e.to_string())));
                }
                Err(RequestError::TimedOut) => {
                    conn.close();
                    return PortalAttempt::Done(Err(PrintError::Failed(
                        "XDG Print portal PreparePrint timed out".into(),
                    )));
                }
                Err(RequestError::Disconnected) => {
                    conn.close();
                    return PortalAttempt::Done(Err(PrintError::Failed(
                        "XDG Print portal disconnected".into(),
                    )));
                }
                Err(RequestError::Cancelled) => {
                    conn.close();
                    return PortalAttempt::Done(Ok(PrintOutcome::Cancelled));
                }
            };

            match classify_portal_response(prep_code) {
                Ok(PrintOutcome::Submitted) => {}
                other => {
                    conn.close();
                    return PortalAttempt::Done(other);
                }
            }

            let print_token = portal::next_token("print");
            let mut print_opts: HashMap<&str, Value> = HashMap::from([
                ("handle_token", Value::from(print_token.as_str())),
                ("modal", Value::from(true)),
            ]);
            if let Some(tok) = prep_results.get("token").and_then(Value::as_u32) {
                print_opts.insert("token", Value::from(tok));
            }

            let print_body = ("", options.job_name_str(), file.as_fd(), print_opts);
            let outcome = match portal::request(
                &conn,
                INTERFACE,
                &print_token,
                "Print",
                &print_body,
                RequestTimeouts { rpc: RPC_TIMEOUT, response: None },
                None,
            ) {
                Ok((code, _)) => classify_portal_response(code),
                Err(RequestError::Unavailable) => {
                    conn.close();
                    return PortalAttempt::Fallback;
                }
                Err(RequestError::Dbus(e)) if portal::is_unavailable(&e) => {
                    conn.close();
                    return PortalAttempt::Fallback;
                }
                Err(RequestError::Dbus(e)) => Err(PrintError::Failed(e.to_string())),
                Err(RequestError::TimedOut) => {
                    Err(PrintError::Failed("XDG Print portal Print timed out".into()))
                }
                Err(RequestError::Disconnected) => {
                    Err(PrintError::Failed("XDG Print portal disconnected".into()))
                }
                Err(RequestError::Cancelled) => Ok(PrintOutcome::Cancelled),
            };
            conn.close();
            PortalAttempt::Done(outcome)
        }
    }

    fn print_with_cli(pdf_path: &Path, options: &PrintOptions) -> PrintResult {
        let path_str = pdf_path.to_string_lossy();
        let lp_args = build_lp_args(options, &path_str);
        match Command::new("lp").args(&lp_args).output() {
            Ok(out) if out.status.success() => return Ok(PrintOutcome::Submitted),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                let msg = if stderr.is_empty() {
                    format!("lp exited with status {}", out.status)
                } else {
                    format!("lp failed: {stderr}")
                };
                return Err(PrintError::Failed(msg));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(PrintError::Failed(format!("failed to invoke lp: {e}"))),
        }

        let lpr_args = build_lpr_args(options, &path_str);
        match Command::new("lpr").args(&lpr_args).output() {
            Ok(out) if out.status.success() => Ok(PrintOutcome::Submitted),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                let msg = if stderr.is_empty() {
                    format!("lpr exited with status {}", out.status)
                } else {
                    format!("lpr failed: {stderr}")
                };
                Err(PrintError::Failed(msg))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(PrintOutcome::Unsupported),
            Err(e) => Err(PrintError::Failed(format!("failed to invoke lpr: {e}"))),
        }
    }

    #[doc(hidden)] pub fn is_supported() -> bool {
        (cfg!(feature = "dbus") && has_display())
            || program_in_path("lp")
            || program_in_path("lpr")
    }

    #[doc(hidden)] pub fn print(source: PreparedSource<'_>, options: &PrintOptions) -> PrintResult {
        let owned_pdf: Vec<u8>;
        let pdf_bytes: &[u8] = match source {
            PreparedSource::Pdf(bytes) => bytes,
            PreparedSource::Pages(pages) => {
                owned_pdf = pdf::encode_pages(&pages, options)?;
                &owned_pdf
            }
            PreparedSource::Html(_) => return Ok(PrintOutcome::Unsupported),
        };

        let temp = TempPdfFile::create(pdf_bytes)?;

        #[cfg(feature = "dbus")]
        if options.shows_dialog() && has_display() {
            match portal::try_portal(&temp.file, options) {
                portal::PortalAttempt::Done(result) => return result,
                portal::PortalAttempt::Fallback => {}
            }
        }

        print_with_cli(&temp.path, options)
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "linux_tests.rs"]
mod tests;
