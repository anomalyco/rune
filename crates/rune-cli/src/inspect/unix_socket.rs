#![forbid(unsafe_code)]

//! Safe Unix domain socket path validation and connect helpers supporting paths longer than
//! `SUN_PATH_MAX` without mutating process-global CWD (`set_current_dir` is not thread-safe).

/// Validates basic invariants of a Unix inspect socket path's raw bytes.
///
/// Paths longer than `SUN_PATH_MAX` are accepted here because `connect_unix_stream` connects
/// through `/proc/self/fd` (Linux) or a short RAII `0o700` temporary alias without altering CWD.
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
pub(crate) fn validate_unix_socket_path_input(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Unix inspect socket path must not be empty".into());
    }
    if bytes.contains(&0) {
        return Err("Unix inspect socket path must not contain NUL bytes".into());
    }
    if bytes.ends_with(b"/") {
        return Err("Unix inspect socket path must end with a socket filename".into());
    }
    let last = bytes.rsplit(|&b| b == b'/').next().unwrap_or(&[]);
    if last.is_empty() || last == b"." || last == b".." {
        return Err("Unix inspect socket path must end with a socket filename".into());
    }
    Ok(())
}

#[cfg(unix)]
mod platform {
    use std::ffi::OsStr;
    use std::fs::DirBuilder;
    use std::io::{self, ErrorKind};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, symlink};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::inspect_mcp::UNIX_SUN_PATH_MAX;

    static ALIAS_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempSocketAlias {
        dir: PathBuf,
        link: PathBuf,
    }

    impl TempSocketAlias {
        fn create(link_name: &str, abs_target: &Path) -> io::Result<Self> {
            let dir = allocate_private_alias_dir()?;
            let link = dir.join(link_name);
            if let Err(err) = symlink(abs_target, &link) {
                std::fs::remove_dir(&dir).ok();
                return Err(err);
            }
            Ok(Self { dir, link })
        }
    }

    impl Drop for TempSocketAlias {
        fn drop(&mut self) {
            std::fs::remove_file(&self.link).ok();
            std::fs::remove_dir(&self.dir).ok();
        }
    }

    fn create_private_dir_in(base: &Path) -> io::Result<PathBuf> {
        let pid = std::process::id();
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        for _ in 0..64 {
            let seq = ALIAS_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("r{pid:x}_{seq:x}"));
            match builder.create(&candidate) {
                Ok(()) => return Ok(candidate),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "failed to allocate temporary Unix socket alias directory",
        ))
    }

    fn allocate_private_alias_dir() -> io::Result<PathBuf> {
        let short_tmp = Path::new("/tmp");
        match create_private_dir_in(short_tmp) {
            Ok(dir) => Ok(dir),
            Err(first_err) => {
                let fallback = std::env::temp_dir();
                if fallback == short_tmp {
                    return Err(first_err);
                }
                create_private_dir_in(&fallback).or(Err(first_err))
            }
        }
    }

    fn absolutize(path: &Path) -> io::Result<PathBuf> {
        if path.is_absolute() {
            Ok(path.to_path_buf())
        } else {
            Ok(std::env::current_dir()?.join(path))
        }
    }

    fn split_socket_path(path: &Path) -> io::Result<(&Path, &OsStr)> {
        let bytes = path.as_os_str().as_bytes();
        if bytes.ends_with(b"/") {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "Unix inspect socket path must end with a socket filename",
            ));
        }
        let file_name = path.file_name().ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidInput,
                "Unix inspect socket path must end with a socket filename",
            )
        })?;
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        Ok((parent, file_name))
    }

    #[cfg(target_os = "linux")]
    fn try_proc_fd_op<T>(
        parent: &Path,
        file_name: &OsStr,
        op: impl FnOnce(&Path) -> io::Result<T>,
    ) -> Option<io::Result<T>> {
        use std::os::unix::io::AsRawFd;

        if !Path::new("/proc/self/fd").is_dir() {
            return None;
        }
        let dir = std::fs::File::open(parent).ok()?;
        let mut alias = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        alias.push(file_name);
        if alias.as_os_str().as_bytes().len() > UNIX_SUN_PATH_MAX {
            return None;
        }
        let res = op(&alias);
        drop(dir);
        match res {
            Ok(val) => Some(Ok(val)),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::AddrInUse
                ) =>
            {
                Some(Err(err))
            }
            Err(_) => None,
        }
    }

    /// Connects to a Unix domain socket at `path`, transparently supporting paths longer than
    /// `UNIX_SUN_PATH_MAX` without mutating process CWD.
    pub(crate) fn connect_unix_stream(path: &Path) -> io::Result<UnixStream> {
        if path.as_os_str().as_bytes().len() <= UNIX_SUN_PATH_MAX {
            return UnixStream::connect(path);
        }
        let (parent, file_name) = split_socket_path(path)?;

        #[cfg(target_os = "linux")]
        if let Some(res) = try_proc_fd_op(parent, file_name, |p: &Path| UnixStream::connect(p)) {
            return res;
        }

        let abs_parent = absolutize(parent)?;
        let parent_alias = TempSocketAlias::create("d", &abs_parent)?;
        let short_path = parent_alias.link.join(file_name);
        if short_path.as_os_str().as_bytes().len() <= UNIX_SUN_PATH_MAX {
            return UnixStream::connect(&short_path);
        }
        drop(parent_alias);

        let abs_socket = absolutize(path)?;
        let file_alias = TempSocketAlias::create("s", &abs_socket)?;
        if file_alias.link.as_os_str().as_bytes().len() > UNIX_SUN_PATH_MAX {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "temporary Unix socket alias exceeds SUN_PATH_MAX ({UNIX_SUN_PATH_MAX} bytes)"
                ),
            ));
        }
        UnixStream::connect(&file_alias.link)
    }

    /// Test helper: binds a Unix listener at an arbitrarily long path without mutating CWD.
    #[cfg(test)]
    pub(crate) fn bind_unix_listener(path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
        use std::os::unix::net::UnixListener;

        if path.as_os_str().as_bytes().len() <= UNIX_SUN_PATH_MAX {
            return UnixListener::bind(path);
        }
        let (parent, file_name) = split_socket_path(path)?;

        #[cfg(target_os = "linux")]
        if let Some(res) = try_proc_fd_op(parent, file_name, |p: &Path| UnixListener::bind(p)) {
            return res;
        }

        let abs_parent = absolutize(parent)?;
        let alias = TempSocketAlias::create("d", &abs_parent)?;
        let short_path = alias.link.join(file_name);
        if short_path.as_os_str().as_bytes().len() > UNIX_SUN_PATH_MAX {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "Unix inspect socket filename {:?} is too long to bind within SUN_PATH_MAX ({UNIX_SUN_PATH_MAX} bytes)",
                    file_name
                ),
            ));
        }
        UnixListener::bind(&short_path)
    }
}

#[cfg(all(unix, test))]
pub(crate) use platform::bind_unix_listener;
#[cfg(unix)]
pub(crate) use platform::connect_unix_stream;
