//! Self-stamping probe binary for cross-OS `rune-update` subprocess torture tests.
//!
//! Embeds a 256-byte `#[used]` static `.data` [`ProbeStampSlot`] (`MAGIC = b"RNUPRBE1"`) backed
//! by `AtomicU8` bytes so copied binaries can be patched in place with version, channel, app
//! name, and fault behavior without recompiling or constant-folding.

#![cfg_attr(unix, allow(unsafe_code))]

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use rune_core::handoff;
use rune_core::time::now;
use rune_update::fault;

const SLOT_LEN: usize = 256;
const MAGIC: &[u8; 8] = b"RNUPRBE1";
// Field byte ranges inside the 256-byte stamp slot:
// [0..8]     magic ("RNUPRBE1")
// [8..40]    app_name (UTF-8, NUL-padded)
// [40..104]  version (UTF-8, NUL-padded)
// [104..136] channel (UTF-8, NUL-padded)
// [136..232] mode (UTF-8, NUL-padded)
// [232..240] extra_u64 (little-endian u64, e.g. slow_parent_exit_ms)
// [240..256] reserved (zeroed)

#[repr(C, align(8))]
struct ProbeStampSlot {
    bytes: [AtomicU8; SLOT_LEN],
}

const fn default_slot() -> ProbeStampSlot {
    let mut raw = [0u8; SLOT_LEN];
    let mut i = 0;
    while i < 8 {
        raw[i] = MAGIC[i];
        i += 1;
    }
    let app = b"rune-probe";
    let mut j = 0;
    while j < app.len() {
        raw[8 + j] = app[j];
        j += 1;
    }
    let ver = b"0.0.1-probe";
    let mut k = 0;
    while k < ver.len() {
        raw[40 + k] = ver[k];
        k += 1;
    }
    let ch = b"dev";
    let mut m = 0;
    while m < ch.len() {
        raw[104 + m] = ch[m];
        m += 1;
    }
    let mode = b"happy";
    let mut n = 0;
    while n < mode.len() {
        raw[136 + n] = mode[n];
        n += 1;
    }

    ProbeStampSlot {
        bytes: init_atomics(raw),
    }
}

const fn init_atomics(raw: [u8; SLOT_LEN]) -> [AtomicU8; SLOT_LEN] {
    let mut out = [const { AtomicU8::new(0) }; SLOT_LEN];
    let mut i = 0;
    while i < SLOT_LEN {
        out[i] = AtomicU8::new(raw[i]);
        i += 1;
    }
    out
}

#[used]
static STAMP: ProbeStampSlot = default_slot();

struct StampInfo {
    app: String,
    version: String,
    channel: String,
    mode: String,
    extra_u64: u64,
}

#[inline(never)]
fn read_stamp() -> StampInfo {
    let mut raw = [0u8; SLOT_LEN];
    for (slot, dst) in STAMP.bytes.iter().zip(raw.iter_mut()) {
        *dst = slot.load(Ordering::Acquire);
    }
    let str_at = |start: usize, end: usize| -> String {
        let slice = &raw[start..end];
        let len = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        String::from_utf8_lossy(&slice[..len]).into_owned()
    };
    let mut extra = [0u8; 8];
    extra.copy_from_slice(&raw[232..240]);
    StampInfo {
        app: str_at(8, 40),
        version: str_at(40, 104),
        channel: str_at(104, 136),
        mode: str_at(136, 232),
        extra_u64: u64::from_le_bytes(extra),
    }
}

fn main() {
    let stamp = read_stamp();
    let args: Vec<String> = std::env::args().collect();

    if args.get(1).map(String::as_str) == Some("--apply-update") {
        rune_update::apply::run_if_asked(|| None);
        std::process::exit(0);
    }

    #[cfg(all(windows, feature = "win-install"))]
    {
        let first = args.get(1).map(String::as_str);
        if !matches!(
            first,
            Some("--version" | "--stage-warm" | "--grandchild-sleep" | "--hold-file")
        ) {
            let probe_stamp_app = stamp.app.clone();
            let probe_stamp_ver = stamp.version.clone();
            let probe_stamp_ch = stamp.channel.clone();
            let data_dir = || {
                std::env::var_os("RUNE_UPDATE_TEST_DATA_DIR")
                    .filter(|v| !v.is_empty())
                    .map(std::path::PathBuf::from)
            };
            let cfg = rune_update::apply::ApplyHostConfig::new(data_dir).with_windows(move || {
                let product = if std::env::var_os("RUNE_UPDATE_TEST_NO_PRODUCT").is_some() {
                    None
                } else {
                    std::env::var_os("RUNE_UPDATE_TEST_PRODUCT_JSON")
                    .and_then(|v| v.into_string().ok())
                    .and_then(|raw| {
                        rune_update::win_install::SetupMeta::from_json_str(&raw).ok()
                    })
                    .map(|meta| meta.to_product())
                    .or_else(|| {
                        let exe_name = std::env::current_exe()
                            .ok()
                            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                            .unwrap_or_else(|| "rune-probe.exe".to_owned());
                        let mut spec = rune_update::win_install::ProductSpec::new(
                            &probe_stamp_app,
                            format!("test.{}", probe_stamp_app),
                            exe_name,
                            &probe_stamp_ver,
                        );
                        spec.feed_channel = probe_stamp_ch.clone();
                        spec.build_channel = probe_stamp_ch;
                        Some(spec)
                    })
                };
                let mut sc = rune_update::windows::supervisor::SupervisorConfig::default();
                sc.product = product;
                sc
            });
            let mut hooks = rune_update::win_install::InstallHooks::default();
            if let Some(log_path) = std::env::var_os("RUNE_UPDATE_TEST_BEFORE_REMOVE_LOG")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
            {
                let mode = std::env::var_os("RUNE_UPDATE_TEST_BEFORE_REMOVE_MODE")
                    .and_then(|v| v.into_string().ok())
                    .unwrap_or_else(|| "ok".to_owned());
                if let Some(ms) = std::env::var_os("RUNE_UPDATE_TEST_BEFORE_REMOVE_TIMEOUT_MS")
                    .and_then(|v| v.into_string().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    hooks = hooks.with_before_remove_timeout(Duration::from_millis(ms));
                }
                hooks = hooks.with_before_remove(std::sync::Arc::new(move |ctx| {
                    let root_existed = ctx.root.exists();
                    if let Ok(mut f) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&log_path)
                    {
                        writeln!(
                            f,
                            "{}|{}|{}|{}|{}",
                            std::process::id(),
                            ctx.purge,
                            ctx.quiet,
                            root_existed,
                            ctx.root.display()
                        )
                        .ok();
                        f.flush().ok();
                    }
                    match mode.as_str() {
                        "err" => Err("simulated before_remove error".to_owned()),
                        "panic" => panic!("simulated before_remove panic"),
                        "hang" => {
                            std::thread::sleep(Duration::from_secs(30));
                            Ok(())
                        }
                        _ => Ok(()),
                    }
                }));
            }
            rune_update::apply::run_if_asked_with_win_install(
                cfg,
                rune_update::win_install::InstallUiText::default(),
                hooks,
            );
        }
    }

    if args.get(1).map(String::as_str) == Some("--version") {
        writeln!(
            std::io::stdout(),
            "{} {} ({})",
            stamp.app,
            stamp.version,
            stamp.channel
        )
        .ok();
        std::io::stdout().flush().ok();
        let warm_env = std::env::var_os("RUNE_STAGE_WARM").is_some()
            || std::env::var_os("OPENCODE_STAGE_WARM").is_some();
        if warm_env {
            let _ = now();
        }
        std::process::exit(0);
    }

    if args.get(1).map(String::as_str) == Some("--stage-warm") {
        if stamp.mode == "crash_before_m" {
            std::process::exit(41);
        }
        let _ = now();
        std::process::exit(0);
    }

    if args.get(1).map(String::as_str) == Some("--grandchild-sleep") {
        let ms = args
            .get(2)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(500);
        std::thread::sleep(Duration::from_millis(ms));
        std::process::exit(0);
    }

    #[cfg(windows)]
    if args.get(1).map(String::as_str) == Some("--hold-file") {
        use std::os::windows::fs::OpenOptionsExt as _;
        let Some(target) = args.get(2) else {
            std::process::exit(2);
        };
        let Some(marker) = args.get(3) else {
            std::process::exit(2);
        };
        let ms = args
            .get(4)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(10_000);
        let _held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(target)
            .expect("open target with share_mode(0)");
        std::fs::write(marker, format!("{}", std::process::id())).ok();
        std::thread::sleep(Duration::from_millis(ms));
        std::process::exit(0);
    }

    let plan = fault::current_plan();
    let mode = plan
        .as_ref()
        .and_then(|p| p.mode.clone())
        .unwrap_or(stamp.mode);
    let slow_ms = plan
        .as_ref()
        .map(|p| p.slow_parent_exit_ms)
        .filter(|&v| v > 0)
        .unwrap_or(stamp.extra_u64);

    if mode == "fuse_mount_fail"
        && std::env::var_os("APPIMAGE_EXTRACT_AND_RUN").as_deref()
            != Some(std::ffi::OsStr::new("1"))
    {
        writeln!(
            std::io::stderr(),
            "dlopen(): error loading libfuse.so.2\nAppImages require FUSE to run."
        )
        .ok();
        std::process::exit(127);
    }

    if mode == "crash_before_m" {
        std::process::exit(42);
    }

    if mode == "hang_before_m" {
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(44);
    }

    // Enter handoff protocol ('M' + optional Linux 'G' gate) with dual-prefix scrub.
    // SAFETY: called once on the main thread at process startup before spawning any threads.
    #[allow(unsafe_code)]
    unsafe {
        handoff::enter_main(Some("OPENCODE_UPDATE"));
    }

    if mode == "crash_after_g_before_r" {
        std::process::exit(43);
    }

    if mode == "hang_after_g_before_r:ignore_sigterm" {
        ignore_sigterm();
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(45);
    }

    if mode == "leak_fd_grandchild"
        && let Ok(exe) = std::env::current_exe()
    {
        Command::new(exe)
            .args(["--grandchild-sleep", "400"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }

    if let Some(ms_str) = mode.strip_prefix("slow_parent_exit_ms:")
        && let Ok(ms) = ms_str.parse::<u64>()
    {
        std::thread::sleep(Duration::from_millis(ms));
    } else if slow_ms > 0 {
        std::thread::sleep(Duration::from_millis(slow_ms));
    }

    if mode == "install_on_quit" {
        std::process::exit(0);
    }

    // Signal Frame-1 readiness ('R') and optional $RUNE_READY_DIR receipt.
    handoff::signal_ready();
    if let Some(dir) = handoff::resolve_ready_dir() {
        let receipt = handoff::ReadyReceipt::new(
            std::process::id(),
            format!("app.{}", stamp.app),
            0,
            stamp.version,
        );
        if let Some(res) = receipt.write_in(Some(dir.as_os_str())) {
            res.ok();
        }
    }
    let _ = now();
}

#[cfg(unix)]
fn ignore_sigterm() {
    // SAFETY: installing `SIG_IGN` for `SIGTERM` is async-signal-safe and standard POSIX.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
}

#[cfg(not(unix))]
fn ignore_sigterm() {}
