//! Zero-cost deterministic fault-injection plan and append-only fault ledger.
//!
//! Entirely gated behind `#[cfg(any(test, feature = "test-hooks"))]` so shipping builds contain
//! zero fault types or symbols. Under `test` or `feature = "test-hooks"`, plans may be scoped to
//! a thread via [`with_fault_plan`] or propagated to child processes strictly via
//! [`FaultPlan::propagate_to_command`] (`RUNE_UPDATE_FAULT_PLAN`, zero `env::set_var`).

#![forbid(unsafe_code)]

#[cfg(any(test, feature = "test-hooks"))]
mod hooks {
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use serde::{Deserialize, Serialize};

    /// Environment variable pointing child helper/probe processes at a JSON [`FaultPlan`] file.
    pub const FAULT_PLAN_ENV: &str = "RUNE_UPDATE_FAULT_PLAN";

    /// Named fault-injection sites shared across pure, Linux, macOS, and Windows update paths.
    #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FaultSite {
        BeforeSwap,
        AfterSwapBeforeSpawn,
        BeforeM,
        AfterMBeforeG,
        AfterGBeforeR,
        AfterRBeforeCleanup,
        SharingViolation,
        DiskFull,
        FuseMountFail,
        RollbackFail,
        Custom(String),
    }

    /// Fault behavior executed when a [`FaultSite`] is hit.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FaultAction {
        Crash(i32),
        HangMs(u64),
        Fail(String),
        RetryThenSucceed { attempts: u32 },
        IgnoreSigterm,
    }

    /// Overridable supervisor timeout budgets (in milliseconds) for fast deterministic torture tests.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Timeouts {
        pub exit_wait_ms: u64,
        pub main_timeout_ms: u64,
        pub first_frame_ms: u64,
        pub fallback_survival_ms: u64,
    }

    impl Default for Timeouts {
        fn default() -> Self {
            Self {
                exit_wait_ms: 30_000,
                main_timeout_ms: 8_000,
                first_frame_ms: 5_000,
                fallback_survival_ms: 500,
            }
        }
    }

    /// Single fault rule pairing a [`FaultSite`] with a [`FaultAction`].
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct FaultRule {
        pub site: FaultSite,
        pub action: FaultAction,
    }

    /// Serializable fault-injection plan shared between parent harnesses and spawned helpers/probes.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct FaultPlan {
        #[serde(default)]
        pub rules: Vec<FaultRule>,
        #[serde(default)]
        pub timeouts: Timeouts,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ledger_path: Option<PathBuf>,
        #[serde(default)]
        pub slow_parent_exit_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mode: Option<String>,
    }

    /// Append-only record written to [`FaultPlan::ledger_path`] whenever a site fires.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LedgerEntry {
        pub pid: u32,
        pub site: FaultSite,
        pub detail: String,
    }

    /// File-backed append-only fault ledger reader/writer.
    #[derive(Clone, Debug)]
    pub struct FaultLedger {
        path: PathBuf,
    }

    impl FaultLedger {
        pub fn new(path: impl Into<PathBuf>) -> Self {
            Self { path: path.into() }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn record(&self, entry: &LedgerEntry) -> io::Result<()> {
            use std::io::Write as _;

            if let Some(parent) = self.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut line = serde_json::to_string(entry)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            line.push('\n');
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            file.write_all(line.as_bytes())?;
            file.sync_data()
        }

        pub fn read_all(&self) -> io::Result<Vec<LedgerEntry>> {
            let text = match std::fs::read_to_string(&self.path) {
                Ok(t) => t,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e),
            };
            let mut entries = Vec::new();
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let entry: LedgerEntry = serde_json::from_str(line)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                entries.push(entry);
            }
            Ok(entries)
        }
    }

    impl FaultPlan {
        pub fn with_rule(mut self, site: FaultSite, action: FaultAction) -> Self {
            self.rules.push(FaultRule { site, action });
            self
        }

        pub fn with_ledger(mut self, path: impl Into<PathBuf>) -> Self {
            self.ledger_path = Some(path.into());
            self
        }

        pub fn action_for(&self, site: &FaultSite) -> Option<&FaultAction> {
            self.rules
                .iter()
                .find(|r| r.site == *site)
                .map(|r| &r.action)
        }

        pub fn load_from_file(path: &Path) -> io::Result<Self> {
            let text = std::fs::read_to_string(path)?;
            serde_json::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }

        /// Serializes this plan to `plan_file` and binds `RUNE_UPDATE_FAULT_PLAN` strictly on
        /// `cmd` (never mutating the parent process environment).
        pub fn propagate_to_command(&self, cmd: &mut Command, plan_file: &Path) -> io::Result<()> {
            if let Some(parent) = plan_file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let bytes = serde_json::to_vec_pretty(self)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            std::fs::write(plan_file, bytes)?;
            cmd.env(FAULT_PLAN_ENV, plan_file);
            Ok(())
        }
    }

    thread_local! {
        static ACTIVE_PLAN: RefCell<Option<FaultPlan>> = const { RefCell::new(None) };
    }

    /// Runs `f` with `plan` installed as the thread-local fault plan, restoring the prior plan on exit.
    pub fn with_fault_plan<R>(plan: FaultPlan, f: impl FnOnce() -> R) -> R {
        struct Guard(Option<FaultPlan>);
        impl Drop for Guard {
            fn drop(&mut self) {
                ACTIVE_PLAN.with(|cell| *cell.borrow_mut() = self.0.take());
            }
        }
        let prev = ACTIVE_PLAN.with(|cell| cell.borrow_mut().replace(plan));
        let _guard = Guard(prev);
        f()
    }

    /// Returns the active [`FaultPlan`], checking thread-local state first and then
    /// `RUNE_UPDATE_FAULT_PLAN` from the child process environment.
    pub fn current_plan() -> Option<FaultPlan> {
        if let Some(plan) = ACTIVE_PLAN.with(|cell| cell.borrow().clone()) {
            return Some(plan);
        }
        let path = PathBuf::from(std::env::var_os(FAULT_PLAN_ENV)?);
        FaultPlan::load_from_file(&path).ok()
    }

    /// Checks whether `site` has a configured fault action and appends to the ledger if configured.
    pub fn check_site(site: &FaultSite) -> Option<FaultAction> {
        let plan = current_plan()?;
        let action = plan.action_for(site).cloned();
        if let Some(ref ledger_path) = plan.ledger_path
            && let Some(ref act) = action
        {
            FaultLedger::new(ledger_path)
                .record(&LedgerEntry {
                    pid: std::process::id(),
                    site: site.clone(),
                    detail: format!("{act:?}"),
                })
                .ok();
        }
        action
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub use hooks::{
    FAULT_PLAN_ENV, FaultAction, FaultLedger, FaultPlan, FaultRule, FaultSite, LedgerEntry,
    Timeouts, check_site, current_plan, with_fault_plan,
};
