# macOS Privileged Updater Helper Design (`SMAppService` + XPC)

- **Status:** Opt-in implementation landed behind non-default Cargo features; **not yet verified end-to-end with a Developer ID-signed, notarized live `SMAppService` root daemon** (see [Prototype go/no-go gate](#prototype-gono-go-gate) and [Phases](#phases)).
- **Tracking:** [#13277](https://github.com/anomalyco/rune/issues/13277), [#13310](https://github.com/anomalyco/rune/issues/13310) (follow-up to [#11893](https://github.com/anomalyco/rune/issues/11893)).
- **Landed on `dev`:**
  - Phase 1: typed, additive replaceability checks (`ReplaceableError`, `check_replaceable_reason`, `MacPlatform::replaceability`).
  - Phase 3: file-only swap/commit/rollback primitives (`crates/rune-update/src/tx/macos_files.rs`), shared UI-free protocol/validation/plist/XPC module (`rune-update` feature `macos-privileged-core`), standalone `crates/rune-update-helper` crate (zero `AppKit`, `CoreServices`, `rune-objc`, `rune-http`, or `rune-core`), and `xpc_connection_get_audit_token` in `scripts/check-apple-private-apis.sh`.
  - Phase 4: opt-in `rune-update` feature `privileged-helper` with `SMAppService` daemon client, additive `MacPlatform::with_privileged_helper` and `HelperApprovalStatus` side-channel methods (no changes to `MacUpdateConfig`, `Target`, or `View`), `open_login_items_settings`, `commit_pending_privileged_update`, and `--apply-update` supervisor wiring.
  - Phase 5 (packaging): opt-in `[bundle.privileged_updater]` support in `rune bundle` (`crates/rune-cli/src/bundle/privileged_updater.rs`), plus `--privileged-updater-bin-path` and `--allow-unsigned-privileged-updater` (#13405).
  - **Not yet verified / remaining:** live Developer ID-signed & notarized `SMAppService` root-daemon E2E (the three Phase 2 go/no-go checks below) and signed macOS CI. Apps opting in must still run the three signed/notarized checks before shipping to end users.

## Problem

On macOS, `rune-update` is an unprivileged, single-binary updater. When a `.app` bundle or its parent directory is not writable by the current user, `MacPlatform::check` (`crates/rune-update/src/macos/mod.rs`) and staging (`crates/rune-update/src/macos/stage.rs`) fall back to `Target::External` (manual download).

Standard (non-admin) accounts, managed Macs, and shared Macs where another user installed the app into `/Applications` must replace the app by hand on every release.

## Decisions on open questions

This section records the maintainer decisions for the three questions in #13277:

1. **Crate placement — separate opt-in crate (`rune-update-helper`), plus narrow seams in `rune-update`.**
   - Keep `rune-update` unprivileged and single-binary by default, with zero new dependencies, binaries, or plists for apps that do not opt in.
   - Put the root `LaunchDaemon` entry point, XPC transport, journal, and `SMAppService` daemon-registration client in a separate workspace crate (`crates/rune-update-helper`) once the prototype passes.
   - Reason: `rune-update`'s `local-tx` feature pulls in `rune-objc` with `features = ["app-kit", "foundation"]` (`crates/rune-update/Cargo.toml`), and `tx::macos` calls `NSWorkspace` and `LSRegisterURL`. A root `LaunchDaemon` runs in the system domain with no Aqua session and must link zero AppKit, GPU, HTTP (`rune-http`), or UI runtime code.
   - `rune-update` exposes only the narrow, additive seams needed to integrate: typed `ReplaceableError` (landed), file-only swap/commit/rollback primitives (no `LSRegisterURL`), validated peer-requirement construction, and a swap/approval hook wired after the prototype passes.

2. **Approval model — one-time admin approval in System Settings (macOS 13+).**
   - Accept one-time approval via `SMAppService.daemonServiceWithPlistName:` in **System Settings → Login Items** (and MDM pre-approval via Managed Login Items by Team ID) as the replacement for the per-update prompt requested in #11893.
   - Once approved, later updates require no password, so `install_on_quit` and `auto_install` keep working.
   - Background checks never register the helper. Declining or revoking approval leaves the installed app untouched, offers the manual download URL, and never records a `FailedApply`.

3. **Orphaned post-swap recovery — restore unless the new bundle is running, matched by inode, with `commit_pending`.**
   - If the supervisor disconnects or the helper restarts after `RENAME_SWAP` and before `commit`, restore the displaced bundle **unless** a live process is executing the swapped-in bundle's recorded `(st_dev, st_ino)` (not merely a matching path string).
   - If the new bundle is running, keep the displaced backup and journal until the new app finishes startup and calls `commit_pending` (because the crashed supervisor's ephemeral transaction token is lost).
   - Bound the orphan state: if the new process exits without calling `commit_pending` (checked on a bounded helper watchdog timer and on the next helper startup), roll back to the displaced bundle.

## Compatibility and non-goals

### Downstream compatibility

- Apps that do not opt in keep identical runtime behavior, binary layout, and Cargo dependency graph.
- Existing `check_replaceable(app, app_name) -> Result<(), String>` and `probe_writable_dir(dir) -> Result<(), String>` remain unchanged; `check_replaceable` delegates to `check_replaceable_reason`.
- **Do not add unconditional fields to `MacUpdateConfig` or unconditional variants to `machine::Target` / `machine::View`.** Downstream hosts construct `MacUpdateConfig` as an exhaustive struct literal (without `..Default::default()`) and match `View` exhaustively. When Phase 4 lands, wire privileged configuration through a builder method (for example on `PlatformBuilder` / `MacPlatform`) and gate any new `Target` / `View` variants behind an opt-in Cargo feature (or surface approval status via an additive side-channel method) so default callers keep compiling without changes.

### Non-goals

- `AuthorizationExecuteWithPrivileges` (deprecated since macOS 10.7), `osascript ... with administrator privileges`, and `SMJobBless` (deprecated in favor of `SMAppService`).
- Private Apple SPI, including `xpc_connection_get_audit_token`. Use only public `xpc_connection_set_peer_code_signing_requirement` (macOS 12+) or `NSXPCConnection.setCodeSigningRequirement:` (macOS 13+).
- Installing, updating, or removing any app other than the bundle containing the helper, or running arbitrary commands as root.
- macOS 12 and older (continue returning `Target::External`).
- Translocated apps or read-only volumes (continue returning `Target::External`).

## Architecture

Everything except the final root-owned unpack, verification, atomic swap, and backup cleanup stays unprivileged in the app and its `--apply-update` supervisor: feed polling, downloads, delta application, `--stage-warm` pre-warming, Launch Services registration, relaunch, and the first-frame watchdog.

```text
app / supervisor (user)                     helper (root, launched on demand)
-----------------------                     ---------------------------------
download, stage, verify as today
prepare(archive_fd, version, [sig]) ----->  fstat(S_ISREG), stream once into
                                            root-owned 0700 dir on dest volume;
                                            verify signature, team, bundle ID,
                                            Gatekeeper, strict SemVer increase
                                    <-----  token (128-bit CSPRNG, single-use)
old app exits
swap(token)                         ----->  check no other-user PID, lock,
                                            journal, RENAME_SWAP, keep backup
LSRegisterURL + launch as user,
wait for first frame
commit(token)                       ----->  remove backup, clear journal, idle-exit
   or rollback(token)               ----->  RENAME_SWAP backup back, remove failed
```

### Replaceability mapping

`check_replaceable_reason` (`crates/rune-update/src/macos/bundle.rs`) probes the parent directory with a short-lived hidden file and checks the `.app` root with `faccessat(AT_FDCWD, path, W_OK, AT_EACCESS)` so a signed bundle directory is never modified during a check. When a probe fails, `statfs` (`MNT_RDONLY`) ensures a `0555` directory on a read-only DMG is classified as `ReadOnlyVolume` rather than `PermissionDenied`.

| `check_replaceable_reason` result | Default (`rune-update`) | With opt-in helper (macOS 13+) |
| --- | --- | --- |
| `Ok(())` | Unprivileged in-place update | Unprivileged in-place update (helper unused and never registered) |
| `Err(PermissionDenied { .. })` | `Target::External` | `Target::Restart` via helper if approved; otherwise approval-required UI carrying the manual download URL |
| `Err(ReadOnlyVolume { .. })` | `Target::External` | `Target::External` |
| `Err(Translocated { .. })` | `Target::External` | `Target::External` |
| `Err(NoParent)` / `Err(NotWritable { .. })` | `Target::External` | `Target::External` |

### Existing seams and required splits

- **Handoff state machine:** `handoff::macos::step` (`crates/rune-update/src/handoff/macos.rs`) is already generic over `<Swap, Child, Pipe>`, so a remote swap token fits without adding new handoff states.
- **Launch Services refresh:** `tx::macos::commit` and `tx::macos::rollback` (`crates/rune-update/src/tx/macos.rs`) currently call `ls_register_url`. `macos::supervisor::run_supervisor` (`crates/rune-update/src/macos/supervisor.rs`) also calls `ls_fallback::ls_register_bundle` after swap, rollback, and commit. Extract file-only `commit_files` / `rollback_files` helpers (without `app-kit` or `CoreServices`) for the root daemon; keep `ls_register_url` in the unprivileged supervisor.
- **Process inspection:** Do not call `tx::macos::running_bundle_pids` (`NSWorkspace`) in the daemon. Use pure-BSD `proc_listpids`, `proc_pidpath`, and `proc_pidinfo` (`PROC_PIDTBSDINFO` for `pbi_uid`, plus `stat` for executable `(st_dev, st_ino)`), matching `crates/rune-update/src/macos/siblings.rs`.
- **Login Items helper:** `SMAppService.openSystemSettingsLoginItems` currently lives in `crates/rune-shell/src/login_item/macos.rs`. `rune-update` must not depend on `rune-shell`; the opt-in client calls `ServiceManagement.framework` (`SMAppService.daemonServiceWithPlistName:` and `openSystemSettingsLoginItems`) directly via `rune-objc`, or the host app calls `rune::login_item::open_settings()`.
- **File-size budget:** `crates/rune-update/src/tx/macos.rs` is at the 800-line ceiling, so extracting the file-only swap primitives must move them into a small sibling module rather than growing `tx/macos.rs`.

## Security model

Assume the XPC client is hostile. Peer code-signing checks are only a first filter: an older signed build of the same app (or a compromised renderer/plugin inside it) could talk to the helper. Every invariant below must hold for any caller.

1. **Public, symmetric XPC peer authentication (no private SPI).**
   - Both ends call `xpc_connection_set_peer_code_signing_requirement` (macOS 12+) before activating/resuming the connection, targeting the **other** peer's identifier:
     - Helper requires `bundle_id` (the app / supervisor).
     - Client requires `helper_identifier` (the daemon).
   - Build requirements from `build_certificate_requirement` (`crates/rune-update/src/trust.rs`), after validating inputs against strict character sets to prevent requirement-string injection: bundle/helper identifiers must contain only ASCII `[A-Za-z0-9.-]` (non-empty, no `"` or `\`), and Team IDs must be 10-character uppercase ASCII alphanumeric (`[A-Z0-9]{10}`).
   - Outside `test-hooks`, the helper refuses to start unless `team` is a `DeveloperId` policy (`MacTeamPolicy::TeamId`, `AnyOf`, or `WithCertificate { certificate: DeveloperId, .. }`) and Gatekeeper/notarization is enabled. Reject `Disabled`, `AppleDevelopment`, `AnyApple`, and arbitrary `Requirement` strings in production helper builds.
   - Never call `xpc_connection_get_audit_token`. When `rune-update-helper` lands, add `xpc_connection_get_audit_token` to `DENY_PATTERNS` in `scripts/check-apple-private-apis.sh`.

2. **No paths from the client.**
   - The helper derives `dest` solely from its own executable path at startup (`proc_pidpath(getpid())`), before any swap, matching `<dest>.app/Contents/<expected-bundle-program>`.
   - Reject `dest` if any path component from `/` to `dest` is a symlink, if `dest` is translocated, if `statfs` reports `MNT_RDONLY`, or if `dest` or any ancestor directory is writable by non-root/non-admin users (for example, `st_uid != 0` or world-writable, or group-writable by a group other than `wheel`/`admin`).
   - Record `(dest_parent_dev, dest_parent_ino)` and the installed executable's `(st_dev, st_ino)` at startup and re-verify before `RENAME_SWAP`.

3. **No verify-then-use (TOCTOU) gap.**
   - The client passes an open file descriptor (`xpc_dictionary_dupfd`) to a `.tar.zst` archive — never a path to a directory or file.
   - The helper calls `fstat(fd)` and requires `S_ISREG` (rejecting FIFOs, sockets, devices, and directories that could block or spoof reads) and `st_size <= max_archive_bytes`.
   - The helper reads from offset 0 **in a single pass** (capped at `max_archive_bytes`, with a wall-clock deadline and `pread` so a shared file-description offset cannot be scrubbed by the client) directly into `tar_zst::unpack_reader_with` (`crates/rune-update/src/tar_zst/unpack.rs`).
   - The destination is a freshly created, root-owned `0700` staging directory on the **same volume** as `dest` (for example `<dest_parent>/.<helper_id>.staging`, created with `O_NOFOLLOW`, verified `st_uid == 0`, `(st_mode & 0o077) == 0`, and `st_dev == dest_parent_dev`).
   - If the client mutates the backing file concurrently through another writable descriptor, either streaming decompression/tar parsing fails or verification of the unpacked root-owned copy fails, and the entire staging directory is deleted. The helper never walks a user-writable tree as root.

4. **Archive extraction, symlinks, ownership, and modes.**
   - macOS `.app` bundles with embedded `.framework`s require relative intra-bundle symlinks (such as `Versions/Current -> A`). Configure `tar_zst::unpack::Policy` with `symlinks: true`, an explicit `required_root` matching `<AppName>.app`, and strict `max_entries`, `max_entry_bytes`, and `max_total_bytes` bounds. `SymlinkTracker::validate_chains` rejects any symlink escaping `required_root`; hardlinks and special files are rejected.
   - `tar_zst::unpack` already normalizes regular file modes to `0o755` or `0o644` and directories to `0o755`, stripping setuid, setgid, and sticky bits.
   - Run extraction with `umask(0o022)` inside the `0o700` staging parent so the staged `.app` itself is `root:wheel` (`0:0`) with `0o755`/`0o644` permissions (readable and executable by standard users once swapped into `/Applications`, yet unreachable while inside the `0o700` staging directory).
   - Explicitly strip `com.apple.quarantine` (and never follow symlinks when calling `lchown` or `removexattr(..., XATTR_NOFOLLOW)`).

5. **Full verification on the root-owned copy (plus optional Ed25519 pinning).**
   - Run `verify_bundle` (`codesign --verify --strict --deep -R=...`, post-verify `TeamIdentifier` membership, and `spctl --assess --type execute`) on the unpacked copy inside the `0o700` staging directory, using the helper's **compiled-in** `bundle_id` and `MacTeamPolicy`.
   - Read `CFBundleIdentifier` and `version_key` from the verified copy using the pure-Rust `read_plist_identity_with_key` parser (`crates/rune-update/src/plist_read.rs`). Do **not** fall back to spawning `/usr/libexec/PlistBuddy` as root.
   - **Optional Ed25519 defense-in-depth:** when `HelperConfig` provides compiled-in Ed25519 public keys (`SIGNING_DOMAIN = "rune-update-v1"`), the helper hashes the exact compressed bytes read from `archive_fd` during the single-pass unpack and verifies the client-supplied signed manifest tuple. Note the **delta-update tradeoff**: a client that reconstructs a `.app` from a binary delta and re-packs it locally into a `.tar.zst` will not match the upstream full-archive SHA-256, so apps enabling Ed25519 archive-digest pinning in the helper must either pass the original full `.tar.zst` on the privileged path or rely on Apple Developer ID + notarization + `spctl` (plus a signed bundle-level digest if added later).

6. **Strict anti-downgrade.**
   - Require `staged_version == requested_version` and `crate::feed::compare_semver(&staged_version, &installed_version) == Some(Ordering::Greater)`. Reject `Less`, `Equal`, and `None` (unparseable versions).
   - `rollback` can only restore the exact bundle displaced by the active transaction (verified by recorded `(st_dev, st_ino)` inside the root-owned staging directory).

7. **No launching or warming as root.**
   - The helper never executes any binary from the staged or installed bundle (no `warm_staged_bundle`, no `--version` probe, no relaunch). The unprivileged supervisor launches the new app as the logged-in user.

8. **Never register from a user-writable install.**
   - Registration is allowed only when `check_replaceable_reason` returns `Err(ReplaceableError::PermissionDenied { .. })` **and** the bundle and its parent are owned by `root` and not writable by the calling user. The helper re-checks this at startup and refuses to run if violated.

9. **Locking without `/tmp` squatting, and single-transaction bounds.**
   - `tx::macos::DestDirLock::acquire` currently creates `/tmp/rune-install-<hex16>.lock`. A root helper must **not** rely on a world-writable `/tmp` lock file, because an unprivileged user can pre-create and hold `LOCK_EX` on it to block updates (or plant a FIFO if opened without `O_NONBLOCK`).
   - Instead, the helper serializes its own transactions and stores its journal in a root-owned `0700` state directory (`/Library/Application Support/<helper_id>/`), and coordinates with concurrent unprivileged/admin `DestDirLock` holders by taking a non-blocking `LOCK_EX` directly on the verified `dest.parent()` directory descriptor (`O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, which is already mutually exclusive with `DestDirLock`'s `LOCK_SH` on `dest.parent()`).
   - On the privileged path, the unprivileged supervisor must **not** acquire `DestDirLock`, avoiding self-deadlock.
   - Enforce at most one active transaction at a time, bounded concurrent XPC connections, and bounded timeouts for `prepare`, `swap`-to-`commit`, and idle exit.

## XPC protocol, state machine, and journal

### Messages

All requests and replies are flat XPC dictionaries with a `protocol_version: u64` (`1`), an `op` string, and bounded field lengths. Unknown keys or mismatched `protocol_version` are rejected.

| Operation | Request fields | Reply | Notes |
| --- | --- | --- | --- |
| `status` | — | `state`, `installed_version`, `pending_version?`, `helper_version` | Read-only. |
| `prepare` | `archive_fd` (fd), `version`, `ed25519_sig?` | `token` (16 random bytes) | Replaces any uncommitted `Prepared` stage owned by the same caller only after cleanup; rejects while `Swapped`. |
| `cancel` | `token` | `ok` | Removes a `Prepared` stage; rejected once `Swapped`. |
| `swap` | `token` | `ok` (or `Busy`) | Fails with `Busy` if another UID has a running process inside `dest`. Acquires lock, writes journal, runs `renamex_np(RENAME_SWAP)`. |
| `commit` | `token` | `ok` | Deletes displaced backup, clears journal, releases lock, schedules idle exit. |
| `rollback` | `token` | `ok` | Swaps displaced backup back via `renamex_np(RENAME_SWAP)`, deletes failed bundle, clears journal, releases lock. |
| `commit_pending` | `version` | `ok` | Used only by a newly launched app after a supervisor crash; succeeds only in `Swapped` when `version == journal.new_version` and the caller's executable `(st_dev, st_ino)` matches `journal.new_exe_id`. |

Tokens are 128-bit CSPRNG values (`rune-rand` / `getentropy`), compared in constant time, single-use, and invalidated on `cancel`, `commit`, `rollback`, or expiry.

### Explicit state machine and journal

Model the helper lifecycle as a single pure `State` enum and `step(&mut State, Event) -> Effects` (matching `handoff::macos::step`):

- `Idle`
- `Preparing { attempt, deadline }`
- `Prepared { token, version, stage_dir, new_exe_id, deadline }`
- `Swapped { token, old_version, new_version, backup_dir, old_exe_id, new_exe_id, deadline }`
- `RollingBack { backup_dir, old_exe_id, new_exe_id }`

Before every filesystem transition in `swap`, `commit`, and `rollback`, the helper atomically writes (temp file + `fsync` + `rename` + parent-dir `fsync`) a `0600` JSON journal inside `/Library/Application Support/<helper_id>/journal.json` recording `phase`, `dest`, `old_version`, `new_version`, `backup_dir`, `old_exe_id`, `new_exe_id`, and `created_at`.

### Crash and disconnect recovery

- **Disconnect during `Preparing` / `Prepared`:** remove `stage_dir`, clear journal, return to `Idle`.
- **Disconnect or helper restart during `Swapped`:**
  1. Scan live processes via `proc_listpids` + `proc_pidpath` + `stat`.
  2. If any process matches `new_exe_id` `(st_dev, st_ino)`, stay in `Swapped` and keep `backup_dir` until `commit_pending` arrives or the process exits without committing (re-checked via `kqueue` `EVFILT_PROC` `NOTE_EXIT` and a bounded deadline).
  3. Otherwise, verify `backup_dir` is still inside the root-owned `0700` staging directory and matches `old_exe_id`, run `renamex_np(RENAME_SWAP)` to restore it, remove the failed bundle, and clear the journal.
- **Multi-user `Busy` check:** before `swap`, inspect all PIDs whose executable lies inside `dest` (excluding the helper itself). If any belongs to a UID other than the requesting client's effective UID (`xpc_connection_get_euid`, public API), return `Busy` without modifying disk.

## Approval, revocation, and self-update

- **Explicit registration only:** `request_approval()` runs only on explicit user action (never from a background check), verifies the non-user-writable precondition, calls `SMAppService.daemonServiceWithPlistName:` → `registerAndReturnError:`, and if status is `SMAppServiceStatusRequiresApproval`, opens **System Settings → Login Items** via `openSystemSettingsLoginItems`.
- **Focus refresh:** re-read `SMAppService.status` when the app regains focus. If revoked (`NotRegistered` / `RequiresApproval`), return to the approval-required state with the manual download URL intact.
- **Replacing the helper itself:** `SMAppService.h` notes that if an update changes a daemon's plist or executable, it must be re-registered (and recommends unregistering first, which terminates a running daemon).
  1. Keep the helper binary minimal and stable, and reuse the same already-signed helper across releases with `preserve_nested_signatures = true` (`crates/rune-cli/src/bundle/nested_sign.rs`) whenever the helper has not changed.
  2. When the helper binary or plist *did* change (detected by comparing the embedded helper's version/CDHash after startup), re-register **only after `commit` has completed**, from the new app, using asynchronous `unregisterWithCompletionHandler:` followed by `registerAndReturnError:`.
  3. If re-registration yields `SMAppServiceStatusRequiresApproval`, surface the approval-required state again (with the manual download fallback).

## `rune bundle` integration

Add an optional `[bundle.privileged_updater]` table in `crates/rune-cli/src/bundle/`:

```toml
[bundle.privileged_updater]
bin = "app-updater"
identifier = "com.example.app.updater"
```

- Copy the helper executable into `Contents/MacOS/<bin>` (or `Contents/Library/LaunchServices/<bin>` matching `BundleProgram`).
- Emit `Contents/Library/LaunchDaemons/<identifier>.plist` containing only `Label`, `BundleProgram`, and `MachServices` (`<identifier> = true`). Omit `RunAtLoad` and `KeepAlive` so `launchd` starts the helper strictly on demand and lets it exit when idle.
- Sign inside-out via `plan_macos_codesign_commands` (`crates/rune-cli/src/bundle/nested_sign.rs`) with hardened runtime and its own `--identifier <identifier>` (respecting `preserve_nested_signatures` for unchanged pre-signed helpers).
- **Fail closed** if the bundle is not configured with a Developer ID signing identity and `--notarize` (Apple requires notarization for apps bundling `SMAppService` LaunchDaemons), unless an explicit local-test override is passed for unsigned development builds.

## Prototype go/no-go gate

Before creating `crates/rune-update-helper` or adding public privileged-update APIs, run a standalone, Developer ID-signed and notarized prototype on macOS 13 and the latest macOS release to verify three behaviors that cannot be confirmed from SDK headers alone:

1. **Changed-helper re-registration:** Does `unregisterWithCompletionHandler:` + `registerAndReturnError:` for a modified, same-team notarized helper require a fresh admin approval in System Settings, and does an unchanged helper (`preserve_nested_signatures`) avoid re-registration altogether?
2. **App Management TCC:** Does macOS App Management privacy protection allow a root `SMAppService` LaunchDaemon to `renamex_np(RENAME_SWAP)` its own containing, same-team `.app` bundle in `/Applications` without triggering a TCC prompt or `EPERM`?
3. **XPC `and notarized` requirement:** Does `xpc_connection_set_peer_code_signing_requirement` accept the `and notarized` clause produced by `build_certificate_requirement` at runtime on both macOS 13 and the latest release (and reject unsigned, ad-hoc, unnotarized, and wrong-team peers)? If `and notarized` is unsupported in dynamic XPC evaluation, keep `DeveloperId` + `identifier` + `subject.OU` on the XPC connection and enforce `and notarized` + `spctl` on the staged bundle (and evaluate `xpc_connection_set_peer_lightweight_code_requirement` on macOS 14.4+).

If (1) forces re-approval even for unchanged helpers, or (2) blocks same-team root swaps without an extra per-user TCC grant, stop and revisit this design before landing daemon code.

## Phased rollout and test matrix

### Phases

1. **Typed replaceability reasons** — *done* (`ReplaceableError`, `check_replaceable_reason`, `MacPlatform::replaceability`).
2. **Signed, notarized live validation** — *pending signing/notarization credentials*; resolve the three go/no-go questions above against a live root `SMAppService` daemon before shipping to production users.
3. **File-only `tx::macos` split + `rune-update-helper` core** — *implemented (opt-in)*: pure state machine, atomic `0600` journal, bounded single-pass `pread` `prepare`, `SecStaticCode` + `spctl` verification, public `libxpc` transport, `scripts/check-apple-private-apis.sh` deny entry for `xpc_connection_get_audit_token`, and non-root hostile-client/recovery unit tests.
4. **Supervisor & opt-in client wiring** — *implemented (opt-in, `privileged-helper` feature)*: remote XPC swap in `macos::supervisor` (without acquiring `DestDirLock`), `commit_pending_privileged_update`, `SMAppService` registration/status/focus-refresh/Login Items helper, and additive `HelperApprovalStatus` side-channel API (no breakage to `MacUpdateConfig`, `Target`, or `View`).
5. **`rune bundle` support & signed CI** — *`[bundle.privileged_updater]` implemented (opt-in, #13405)* in `crates/rune-cli/src/bundle/privileged_updater.rs` (copies the helper to `bundle_program`, emits `Contents/Library/LaunchDaemons/<identifier>.plist` via `render_launch_daemon_plist`, signs inside-out with hardened runtime and `--identifier` while respecting `preserve_nested_signatures`, and fails closed without a `Developer ID Application:` identity and `--notarize` unless `--allow-unsigned-privileged-updater` is passed). Signed macOS CI remains pending signing/notarization credentials.

### Test matrix

| Scenario | Where |
| --- | --- |
| `ReplaceableError` classification (`EROFS`, `MNT_RDONLY`, `EACCES`, `EPERM`, `AppTranslocation`, `NoParent`, `ENOENT`) | `crates/rune-update/src/macos/bundle_tests.rs` (no root) |
| Helper state machine and journal recovery with a fault injected at every step | Unit tests (no root) |
| Hostile client: wrong team, wrong bundle ID, equal/older/invalid version, escaping symlink, hardlink, setuid bit, FIFO/dir fd, oversized archive, archive mutated mid-read, requirement-string injection, bad/reused/expired token, `commit_pending` from wrong inode | Unit and integration tests (no root) |
| Real root `RENAME_SWAP`, `commit`, `rollback`, killed client (with and without running new binary), killed helper, other-user `Busy`, `/tmp` lock squat | Disposable macOS CI VM (`launchctl bootstrap system`) |
| Developer ID signing, notarization, XPC peer requirement accepts same-team build and rejects another team's | Signed macOS CI job (requires signing/notarization secrets) |
| Approve, decline, revoke, unchanged-helper update, changed-helper update, standard (non-admin) account in `/Applications` | Manual release checklist (System Settings approval) |
