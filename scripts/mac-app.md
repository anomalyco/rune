# Installing a Rune app

`scripts/mac-app --name Demo --id com.example.demo --exe demo --bin target/release/demo`
stages and signs a bundle beside its destination, asks the running app to quit,
atomically exchanges the bundles, then launches the replacement. `--icon`,
`--scheme`, `--document-type`, `--import-type`, `--mic`, `--wait-idle SECONDS`,
`MAC_APP_SIGN`, and arguments after `--` configure the bundle and relaunch.
Launches are normal, not occluded: an occluded first frame can prevent Rune from
reaching readiness.

Use `--bundle path/to/Demo.app` instead of `--bin` to install an already signed
bundle. `--only-relaunch` updates a closed app without opening it. When no explicit
app arguments are supplied, running instances' exact arguments are preserved.
`--stamp PATH --revision REV` publishes a revision stamp under the install lock
only after success. These options also serve remote updaters; transfer each bundle
to its own directory and invoke this installer on the destination machine.

The replacement must write its Rune ready receipt within 15 seconds. Each launch
gets a unique `RUNE_READY_DIR`; the receipt must identify its PID and bundle ID.
`--no-rune-ready` is only for binaries built before Rune's readiness protocol.
Failed launch or readiness restores the previous bundle with another atomic
exchange and reopens it. If the failed app refuses Cocoa quit, the installed
bundle is still restored, but no overlapping copy is opened. Desktop apps are
never force-quit.

## Bundle built by `--bin`

`--bin` builds a development bundle and installs it to `~/Applications/<name>.app`:

- Copies the `--bin` executable to `Contents/MacOS/<exe>`, and copies `--icon`
  (when given) to `Contents/Resources/icon.icns`.
- Writes `Contents/Info.plist` with:
  - `CFBundleName` and `CFBundleDisplayName`: `<name>`
  - `CFBundleIdentifier`: `<id>`
  - `CFBundleExecutable`: `<exe>`
  - `CFBundleIconFile`: `icon`
  - `CFBundlePackageType`: `APPL`
  - `CFBundleShortVersionString`: `0.0.1` (hardcoded; no `CFBundleVersion`)
  - `LSMinimumSystemVersion`: `13.0`
  - `NSHighResolutionCapable`: `true`
  - `CFBundleURLTypes` (when `--scheme` is given, with `CFBundleURLName` set to
    `<id>` and `CFBundleURLSchemes` set to `[<scheme>]`)
  - `CFBundleDocumentTypes` and `UTExportedTypeDeclarations` (for each repeatable
    `--document-type <uti>:<extension>[:<role>]`: writes a `CFBundleDocumentTypes`
    entry with `CFBundleTypeName` `<uti>`, `LSItemContentTypes` `[<uti>]`,
    `CFBundleTypeRole` `<role>` defaulting to `Viewer`, and `LSHandlerRank`
    `Owner`, plus a `UTExportedTypeDeclarations` entry with `UTTypeIdentifier`
    and `UTTypeDescription` `<uti>`, `UTTypeConformsTo`
    `["public.data", "public.content"]`, and `public.filename-extension` tags;
    `<extension>` may be comma-separated and strips an optional leading `.`)
  - `CFBundleDocumentTypes` for existing system types (for each repeatable
    `--import-type <uti>[:<role>]`: writes only a `CFBundleDocumentTypes` entry
    with `CFBundleTypeRole` `<role>` defaulting to `Viewer` and `LSHandlerRank`
    `Alternate`)
  - `NSMicrophoneUsageDescription` (when `--mic` is given)
- Registers the installed bundle with `lsregister -f` when `--scheme`,
  `--document-type`, or `--import-type` is given so LaunchServices picks up URL
  schemes and document types for `App::on_open_url` and `App::on_open_files`.
- Signs the bundle with `codesign --force --sign <identity>`, where `<identity>`
  is `MAC_APP_SIGN` if set or ad hoc (`-`) otherwise. It does not pass
  `--options runtime`, `--timestamp`, or `--entitlements`. If signing with
  `MAC_APP_SIGN` fails, the script prints a warning to stderr and falls back to
  ad-hoc signing (`-`).

This is a development install and cannot be notarized. A distributable,
notarizable release bundle needs real version keys (`CFBundleShortVersionString`
and `CFBundleVersion`), any required entitlements (such as
`com.apple.security.device.audio-input` for microphone access under Hardened
Runtime), signing with a `Developer ID Application` identity using
`--options runtime --timestamp` (including any nested binaries, with no ad-hoc
fallback), submission with `xcrun notarytool`, and stapling with
`xcrun stapler`.

Once you have built and signed a release bundle, `scripts/mac-app --bundle
path/to/Demo.app` installs it into `~/Applications/<name>.app` unchanged,
preserving symlinks without modifying `Info.plist` or re-signing it.

## Shared install protocol

Rune and HiveMind land use the same protocol:

1. Resolve the target path, then take an exclusive POSIX `flock` on the persistent
   sibling `.<bundle filename>.install.lock`. Never unlink the lock file.
2. Hold the lock through staging, idle/busy waits, process capture, swap, readiness,
   rollback and cleanup. A caller delegating to this installer must not hold the
   same lock in its parent process.
3. Stage in a unique sibling `.<bundle filename>.install-*` directory. Existing
   bundles are exchanged using `renamex_np(RENAME_SWAP)` on macOS. There is no
   remove-then-rename fallback. First installs use a single rename.
4. The staging path now contains the previous bundle. Delete it only after the
   replacement is ready or rollback has restored the previous bundle.

An uncatchable interruption leaves a complete bundle at the live path and the
other complete bundle at the unique staging path. Recovery failures retain that
path and report it. Never sweep these retained backups as part of another install.
The lock is released by the kernel when its owner exits.

During rollout, let installers using the old protocol finish before admitting
new installs. An already-running old installer cannot be made to honor a new lock.

Regression tests use fake bundles only:

```sh
python3 scripts/mac_app_install_tests.py
```
