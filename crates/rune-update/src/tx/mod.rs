//! Transactional bundle replacement skeleton (`BundleTx`) and persistent install locking
//! (`InstallLock`) shared between in-app updates and `rune bundle --install`.

// Workspace lints deny unsafe_code here; narrow OS FFI lives in `lock.rs` and Linux `sys.rs`.

use std::path::{Path, PathBuf};

use crate::model::UpdateError;

pub mod lock;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "linux")]
pub(crate) mod sys;
#[cfg(windows)]
pub mod windows;

pub use lock::InstallLock;

/// Explicit state machine governing a local bundle swap transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TxState {
    #[default]
    Idle,
    Locked,
    Swapped,
    Verified,
    Committed,
    RolledBack,
    Failed,
}

/// Events advancing [`TxState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxEvent {
    LockAcquired,
    SwapSucceeded,
    SwapFailed,
    VerifySucceeded,
    VerifyFailed,
    CommitSucceeded,
    RollbackSucceeded,
    RollbackFailed,
}

/// Pure transition function for [`TxState`].
pub const fn step_tx(state: TxState, event: TxEvent) -> Option<TxState> {
    match (state, event) {
        (TxState::Idle, TxEvent::LockAcquired) => Some(TxState::Locked),
        (TxState::Locked, TxEvent::SwapSucceeded) => Some(TxState::Swapped),
        (TxState::Locked, TxEvent::SwapFailed) => Some(TxState::Failed),
        (TxState::Swapped, TxEvent::VerifySucceeded) => Some(TxState::Verified),
        (TxState::Swapped, TxEvent::VerifyFailed) => Some(TxState::Swapped),
        (TxState::Verified, TxEvent::CommitSucceeded) => Some(TxState::Committed),
        (TxState::Swapped | TxState::Verified, TxEvent::RollbackSucceeded) => {
            Some(TxState::RolledBack)
        }
        (TxState::Swapped | TxState::Verified, TxEvent::RollbackFailed) => Some(TxState::Failed),
        _ => None,
    }
}

/// OS swap record returned by the platform transaction backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapHandle {
    pub live_path: PathBuf,
    pub staged_path: PathBuf,
    pub backup_path: PathBuf,
    pub strategy: &'static str,
}

/// Transactional bundle installer holding an exclusive install lock across the swap.
pub struct BundleTx {
    live_path: PathBuf,
    state: TxState,
    #[cfg(not(target_os = "macos"))]
    lock: Option<InstallLock>,
    #[cfg(target_os = "macos")]
    lock: Option<macos::DestDirLock>,
    swap: Option<SwapHandle>,
}

impl BundleTx {
    pub fn new(live_path: impl Into<PathBuf>) -> Self {
        Self {
            live_path: live_path.into(),
            state: TxState::Idle,
            lock: None,
            swap: None,
        }
    }

    pub fn state(&self) -> TxState {
        self.state
    }

    pub fn live_path(&self) -> &Path {
        &self.live_path
    }

    /// Acquires the exclusive install lock protecting `live_path` (destination parent directory
    /// `flock` with zero dotfiles on macOS, persistent `.{live_name}.install.lock` elsewhere).
    pub fn acquire_lock(&mut self, blocking: bool) -> Result<(), UpdateError> {
        if self.state != TxState::Idle {
            return Err(UpdateError::handoff(format!(
                "cannot acquire BundleTx lock in state {:?}",
                self.state
            )));
        }
        #[cfg(not(target_os = "macos"))]
        let lock = InstallLock::acquire(&self.live_path, blocking)?;
        #[cfg(target_os = "macos")]
        let lock = macos::DestDirLock::acquire(&self.live_path, blocking)?;
        self.lock = Some(lock);
        self.state = step_tx(self.state, TxEvent::LockAcquired).unwrap_or(TxState::Locked);
        Ok(())
    }

    /// Atomically swaps `staged_path` into `live_path` using the OS transaction backend.
    pub fn swap(&mut self, staged_path: &Path) -> Result<&SwapHandle, UpdateError> {
        if self.state != TxState::Locked {
            return Err(UpdateError::handoff(format!(
                "cannot swap BundleTx in state {:?}",
                self.state
            )));
        }
        let res = os_swap(&self.live_path, staged_path);
        match res {
            Ok(handle) => {
                self.swap = Some(handle);
                self.state =
                    step_tx(self.state, TxEvent::SwapSucceeded).unwrap_or(TxState::Swapped);
                Ok(self.swap.as_ref().expect("swap just stored"))
            }
            Err(err) => {
                self.state = step_tx(self.state, TxEvent::SwapFailed).unwrap_or(TxState::Failed);
                Err(err)
            }
        }
    }

    /// Marks the swapped replacement verified.
    pub fn mark_verified(&mut self) -> Result<(), UpdateError> {
        let Some(next) = step_tx(self.state, TxEvent::VerifySucceeded) else {
            return Err(UpdateError::handoff(format!(
                "cannot mark BundleTx verified in state {:?}",
                self.state
            )));
        };
        self.state = next;
        Ok(())
    }

    /// Commits a verified swap and cleans up displaced backup artifacts.
    pub fn commit(&mut self) -> Result<(), UpdateError> {
        if self.state != TxState::Verified {
            return Err(UpdateError::handoff(format!(
                "cannot commit BundleTx in state {:?}",
                self.state
            )));
        }
        if let Some(ref handle) = self.swap {
            os_commit(handle)?;
        }
        self.state = step_tx(self.state, TxEvent::CommitSucceeded).unwrap_or(TxState::Committed);
        Ok(())
    }

    /// Reverses an uncommitted swap back to the displaced original bundle.
    pub fn rollback(&mut self) -> Result<(), UpdateError> {
        let Some(handle) = self.swap.as_ref() else {
            return Err(UpdateError::handoff("no swap handle to roll back"));
        };
        match os_rollback(handle) {
            Ok(()) => {
                self.state =
                    step_tx(self.state, TxEvent::RollbackSucceeded).unwrap_or(TxState::RolledBack);
                Ok(())
            }
            Err(err) => {
                self.state =
                    step_tx(self.state, TxEvent::RollbackFailed).unwrap_or(TxState::Failed);
                Err(err)
            }
        }
    }
}

fn os_swap(live_path: &Path, staged_path: &Path) -> Result<SwapHandle, UpdateError> {
    #[cfg(target_os = "linux")]
    {
        linux::swap(live_path, staged_path)
    }
    #[cfg(target_os = "macos")]
    {
        macos::swap(live_path, staged_path)
    }
    #[cfg(windows)]
    {
        windows::swap(live_path, staged_path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (live_path, staged_path);
        Err(UpdateError::unsupported(
            "BundleTx swap is unsupported on this OS",
        ))
    }
}

fn os_commit(handle: &SwapHandle) -> Result<(), UpdateError> {
    #[cfg(target_os = "linux")]
    {
        linux::commit(handle)
    }
    #[cfg(target_os = "macos")]
    {
        macos::commit(handle)
    }
    #[cfg(windows)]
    {
        windows::commit(handle)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = handle;
        Err(UpdateError::unsupported(
            "BundleTx commit is unsupported on this OS",
        ))
    }
}

fn os_rollback(handle: &SwapHandle) -> Result<(), UpdateError> {
    #[cfg(target_os = "linux")]
    {
        linux::rollback(handle)
    }
    #[cfg(target_os = "macos")]
    {
        macos::rollback(handle)
    }
    #[cfg(windows)]
    {
        windows::rollback(handle)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = handle;
        Err(UpdateError::unsupported(
            "BundleTx rollback is unsupported on this OS",
        ))
    }
}
