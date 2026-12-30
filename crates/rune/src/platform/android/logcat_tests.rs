#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::logcat::{
    RedirectPlan, fd_is_dev_null, is_same_null_device, redirect_fds_to_pipe, redirect_plan_for_fds,
    stat_dev_null,
};

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempFilePath(PathBuf);

impl TempFilePath {
    fn new(tag: &str) -> Self {
        let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-android-logcat-test-{}-{tag}-{id}.tmp",
            std::process::id()
        ));
        Self(path)
    }
}

impl Drop for TempFilePath {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

fn open_pipe() -> (OwnedFd, OwnedFd) {
    let mut fds: [libc::c_int; 2] = [0; 2];
    // SAFETY: `fds` is a valid 2-int buffer for `pipe`.
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0, "pipe() failed: {}", std::io::Error::last_os_error());
    // SAFETY: `pipe` succeeded and returned two newly owned open file descriptors.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

fn open_dev_null() -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
        .expect("open /dev/null")
}

fn zeroed_stat() -> libc::stat {
    // SAFETY: `libc::stat` is a plain C data struct with no invalid bit patterns.
    unsafe { std::mem::zeroed() }
}

#[test]
fn fd_is_dev_null_matches_only_dev_null() {
    let null_stat = stat_dev_null().expect("stat /dev/null");
    let dev_null = open_dev_null();
    let dev_null_dup = dev_null.try_clone().expect("dup /dev/null");
    assert!(fd_is_dev_null(dev_null.as_raw_fd(), &null_stat));
    assert!(fd_is_dev_null(dev_null_dup.as_raw_fd(), &null_stat));

    let (pipe_r, pipe_w) = open_pipe();
    assert!(!fd_is_dev_null(pipe_r.as_raw_fd(), &null_stat));
    assert!(!fd_is_dev_null(pipe_w.as_raw_fd(), &null_stat));

    let tmp_path = TempFilePath::new("regular");
    let tmp_file = File::create(&tmp_path.0).expect("create temp file");
    assert!(!fd_is_dev_null(tmp_file.as_raw_fd(), &null_stat));

    if let Ok(dev_zero) = File::open("/dev/zero") {
        assert!(!fd_is_dev_null(dev_zero.as_raw_fd(), &null_stat));
    }

    assert!(!fd_is_dev_null(-1, &null_stat));
}

#[test]
#[allow(clippy::unnecessary_cast)]
fn is_same_null_device_handles_cross_mount_and_synthetic_rdev() {
    let mut null_stat = zeroed_stat();
    null_stat.st_mode = libc::S_IFCHR as _;
    null_stat.st_dev = 10;
    null_stat.st_ino = 3;
    null_stat.st_rdev = 0x0103;

    // Different mount (dev/ino), same non-zero char device number.
    let mut cross_mount = zeroed_stat();
    cross_mount.st_mode = libc::S_IFCHR as _;
    cross_mount.st_dev = 99;
    cross_mount.st_ino = 42;
    cross_mount.st_rdev = 0x0103;
    assert!(is_same_null_device(&cross_mount, &null_stat));

    // Different char device (e.g. a TTY or /dev/zero).
    let mut other_chr = cross_mount;
    other_chr.st_rdev = 0x0105;
    assert!(!is_same_null_device(&other_chr, &null_stat));

    // Non-character file sharing dev/ino/rdev must never match.
    let mut fifo = null_stat;
    fifo.st_mode = libc::S_IFIFO as _;
    assert!(!is_same_null_device(&fifo, &null_stat));

    // Synthetic char devices with st_rdev == 0 match only on identical (st_dev, st_ino).
    let mut synth_null = zeroed_stat();
    synth_null.st_mode = libc::S_IFCHR as _;
    synth_null.st_dev = 1;
    synth_null.st_ino = 2;
    synth_null.st_rdev = 0;

    let mut synth_other = synth_null;
    synth_other.st_ino = 7;
    assert!(is_same_null_device(&synth_null, &synth_null));
    assert!(!is_same_null_device(&synth_other, &synth_null));
}

#[test]
fn redirect_plan_checks_each_fd_and_respects_opt_out() {
    let null_out = open_dev_null();
    let null_err = open_dev_null();
    let (_out_r, live_out) = open_pipe();
    let (_err_r, live_err) = open_pipe();

    // Real Android Zygote: both descriptors point at /dev/null.
    let both = redirect_plan_for_fds(true, null_out.as_raw_fd(), null_err.as_raw_fd());
    assert_eq!(both, RedirectPlan { stdout: true, stderr: true });
    assert!(both.any());

    // Explicit opt-out skips redirection even when both descriptors are /dev/null.
    let opted_out = redirect_plan_for_fds(false, null_out.as_raw_fd(), null_err.as_raw_fd());
    assert_eq!(opted_out, RedirectPlan::NONE);
    assert!(!opted_out.any());

    // Host/simulator with live pipes (e.g. APKSim): neither descriptor is redirected.
    let live = redirect_plan_for_fds(true, live_out.as_raw_fd(), live_err.as_raw_fd());
    assert_eq!(live, RedirectPlan::NONE);
    assert!(!live.any());

    // Mixed: only the /dev/null descriptor is redirected.
    assert_eq!(
        redirect_plan_for_fds(true, null_out.as_raw_fd(), live_err.as_raw_fd()),
        RedirectPlan { stdout: true, stderr: false }
    );
    assert_eq!(
        redirect_plan_for_fds(true, live_out.as_raw_fd(), null_err.as_raw_fd()),
        RedirectPlan { stdout: false, stderr: true }
    );
}

#[test]
fn redirect_fds_to_pipe_replaces_only_selected_descriptor() {
    let mut fake_stdout = open_dev_null();
    let (host_err_r, host_err_w) = open_pipe();
    let mut fake_stderr = File::from(host_err_w);
    let (log_r, log_w) = open_pipe();

    let plan = redirect_plan_for_fds(true, fake_stdout.as_raw_fd(), fake_stderr.as_raw_fd());
    assert_eq!(plan, RedirectPlan { stdout: true, stderr: false });

    // SAFETY: all three descriptors are owned by this test and distinct from process stdio.
    unsafe {
        redirect_fds_to_pipe(
            plan,
            fake_stdout.as_raw_fd(),
            fake_stderr.as_raw_fd(),
            log_w.as_raw_fd(),
        );
    }
    drop(log_w);

    fake_stdout.write_all(b"to-logcat\n").expect("write stdout");
    fake_stderr.write_all(b"to-host-stderr\n").expect("write stderr");
    drop(fake_stdout);
    drop(fake_stderr);

    let mut log_buf = String::new();
    File::from(log_r).read_to_string(&mut log_buf).expect("read log pipe");
    assert_eq!(log_buf, "to-logcat\n");

    let mut err_buf = String::new();
    File::from(host_err_r).read_to_string(&mut err_buf).expect("read host stderr pipe");
    assert_eq!(err_buf, "to-host-stderr\n");
}
