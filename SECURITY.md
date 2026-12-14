# Security Policy

## IMPORTANT

AI-generated and automated scanner-dump security reports are not accepted due to high volume and low signal-to-noise ratio. Submitting AI-generated or automated scanner-dump reports results in an automatic ban from the project.

## Supported Versions

Rune is pre-release. Downstream applications pin commits from the fast-forward-only `dev` branch, which is never rewritten.

| Branch / Target | Supported | Notes |
| --- | --- | --- |
| `dev` (`HEAD`) | Yes | Security fixes are verified against and landed on `dev` `HEAD`. |
| Older `dev` commits | No | Re-verify against `dev` `HEAD` before reporting; downstream apps bump their pinned revision. |

## Threat Model & Scope

Rune is a client-side Rust GPU UI framework (`crates/rune*`) and developer CLI (`crates/rune-cli`). It runs inside the host application's process privilege boundary, not as a multi-tenant sandbox.

### In Scope

- **Memory safety & soundness:** Undefined behavior, out-of-bounds memory access, or soundness bugs in Rune crates (`crates/rune*`) or vendored patches (`vendor/*.patch`).
- **Untrusted input, resource limits & update verification:** Bounds or resource-limit bypasses (`ImageLimits`, `SvgLimits`, wire frame caps) or parser/sanitizer bypasses on untrusted input in `rune-image`, `rune-preview`, `rune-edit`, `rune-transfer`, and `rune-update` (Ed25519 signature verification, `tar_zst` traversal guards, binary delta bounds, and Authenticode verification).
- **Inspection socket isolation:** Escape of `--inspect-socket` from its opt-in debug/tooling gate or its loopback-only bind enforcement.
- **CLI parsing & packaging:** Command injection or manifest, XML/plist, or archive path-traversal bugs in `rune-cli`.

### Out of Scope

| Category | Why it is out of scope |
| --- | --- |
| Opt-in `--inspect-socket` access from local loopback | Local loopback access is intentional when a developer or harness explicitly enables the debug socket. |
| Local environment & config tampering | Users with write access to `Cargo.toml`, `rune.toml`, environment variables, or local files already share the host privilege boundary. |
| Downstream application logic | Vulnerabilities caused by host application code, custom handlers, or third-party integrations belong to the downstream project. |
| Unreachable upstream crate advisories | Dependency advisories that cannot be reached through Rune's compiled features or code paths are not Rune vulnerabilities. |

# Reporting Security Issues

**Never post vulnerability details in public GitHub issues, pull requests, or discussions.**

### Primary Channel

Email **[security@anoma.ly](mailto:security@anoma.ly)** with the following information:

1. **Affected location:** Crate name and `file:line` reference.
2. **Commit SHA:** The `dev` commit SHA where you reproduced the issue.
3. **Minimal clean-room reproduction:** Plain-text steps or minimal snippet only — **no binaries or archive attachments**.
4. **Impact summary:** What security boundary is crossed and what an attacker can achieve.

### Secondary Channel

You may also submit a report through [GitHub Private Vulnerability Reporting](https://github.com/anomalyco/rune/security/advisories/new) when enabled on the repository.

### Response Timeline

We target an initial acknowledgement within **6 business days**, followed by coordinated status updates through triage, verification, and fix landing on `dev`.
