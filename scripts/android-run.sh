#!/usr/bin/env bash
# Build (and optionally install + launch) an Android APK for a Rune example without Gradle.
# Usage: scripts/android-run.sh [options] [example-dir]
#   --build-only                 Build and sign the APK without installing or launching
#   --release                    Build native libraries with Cargo release profile
#   --abi arm64-v8a|armeabi-v7a|x86_64|x86  Target Android ABI (default: x86_64)
#   --compress-native-libs       Deflate lib/<abi>/*.so and classes*.dex (-9) and set
#                                android:extractNativeLibs="true" if omitted (opt-in)
#   --minify                     Shrink/optimize DEX with R8 (falls back to d8 if unavailable)
#   --proguard-rules <file>      Extra R8/ProGuard keep rules file (repeatable)
#   --compact                    Shorthand enabling --compress-native-libs and --minify
#   --strip <none|debuginfo|symbols>
#                                Native .so strip mode for the packaged APK (default: debuginfo;
#                                symbols runs llvm-strip --strip-all, none keeps symbols)
#   --keep-debug-symbols         Shorthand for --strip none; keep DWARF debug symbols in the
#                                packaged .so instead of stripping the staged copy
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUILD_ONLY=0
PROFILE="debug"
CARGO_PROFILE_ARGS=()
ABI="x86_64"
COMPRESS_NATIVE_LIBS=0
MINIFY=0
STRIP_MODE=""
STRIP_SET=0
KEEP_DEBUG_SYMBOLS=0
USER_PROGUARD_RULES=()
EXAMPLE_DIR="examples/android-hello"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --build-only) BUILD_ONLY=1 ;;
    --release) PROFILE="release"; CARGO_PROFILE_ARGS=(--release) ;;
    --abi)
      if [ "$#" -lt 2 ]; then
        echo "missing value for --abi" >&2
        exit 2
      fi
      shift
      ABI="$1"
      ;;
    --abi=*) ABI="${1#--abi=}" ;;
    --compress-native-libs) COMPRESS_NATIVE_LIBS=1 ;;
    --minify) MINIFY=1 ;;
    --compact)
      COMPRESS_NATIVE_LIBS=1
      MINIFY=1
      ;;
    --strip)
      if [ "$#" -lt 2 ]; then
        echo "missing value for --strip" >&2
        exit 2
      fi
      shift
      STRIP_MODE="$1"
      STRIP_SET=1
      ;;
    --strip=*)
      STRIP_MODE="${1#--strip=}"
      STRIP_SET=1
      ;;
    --keep-debug-symbols) KEEP_DEBUG_SYMBOLS=1 ;;
    --proguard-rules)
      if [ "$#" -lt 2 ]; then
        echo "missing value for --proguard-rules" >&2
        exit 2
      fi
      shift
      USER_PROGUARD_RULES+=("$1")
      ;;
    --proguard-rules=*) USER_PROGUARD_RULES+=("${1#--proguard-rules=}") ;;
    --help|-h)
      sed -n '2,16p' "$0"
      exit 0
      ;;
    -*)
      echo "unknown option: $1" >&2
      exit 2
      ;;
    *) EXAMPLE_DIR="$1" ;;
  esac
  shift
done

if [ "$STRIP_SET" -eq 1 ]; then
  case "$STRIP_MODE" in
    none|debuginfo|symbols) ;;
    *)
      echo "invalid --strip '$STRIP_MODE' (expected none, debuginfo, or symbols)" >&2
      exit 2
      ;;
  esac
  if [ "$KEEP_DEBUG_SYMBOLS" -eq 1 ] && [ "$STRIP_MODE" != "none" ]; then
    echo "--keep-debug-symbols conflicts with --strip $STRIP_MODE" >&2
    exit 2
  fi
elif [ "$KEEP_DEBUG_SYMBOLS" -eq 1 ]; then
  STRIP_MODE="none"
else
  STRIP_MODE="debuginfo"
fi

case "$ABI" in
  arm64-v8a)
    TARGET="aarch64-linux-android"
    NDK_CLANG_PREFIX="aarch64-linux-android"
    ;;
  armeabi-v7a)
    TARGET="armv7-linux-androideabi"
    NDK_CLANG_PREFIX="armv7a-linux-androideabi"
    ;;
  x86_64)
    TARGET="x86_64-linux-android"
    NDK_CLANG_PREFIX="x86_64-linux-android"
    ;;
  x86)
    TARGET="i686-linux-android"
    NDK_CLANG_PREFIX="i686-linux-android"
    ;;
  *)
    echo "unsupported ABI: $ABI (expected arm64-v8a, armeabi-v7a, x86_64, or x86)" >&2
    exit 2
    ;;
esac

for rule in ${USER_PROGUARD_RULES[@]+"${USER_PROGUARD_RULES[@]}"}; do
  if [ ! -f "$rule" ]; then
    echo "ProGuard/R8 rules file not found: $rule" >&2
    exit 1
  fi
done

SRC_MANIFEST="$ROOT/$EXAMPLE_DIR/AndroidManifest.xml"
if [ ! -f "$SRC_MANIFEST" ]; then
  echo "AndroidManifest.xml not found: $SRC_MANIFEST" >&2
  exit 1
fi

prepare_manifest_for_compressed_libs() {
  python3 - "$1" "${2:-}" <<'PY'
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

ANDROID_NS = "http://schemas.android.com/apk/res/android"
ATTR = f"{{{ANDROID_NS}}}extractNativeLibs"

src = Path(sys.argv[1])
dst = Path(sys.argv[2]) if len(sys.argv) > 2 and sys.argv[2] else None

prefixes = {}
try:
    for _, (prefix, uri) in ET.iterparse(src, events=("start-ns",)):
        if prefix and uri not in prefixes:
            prefixes[uri] = prefix
            ET.register_namespace(prefix, uri)
    tree = ET.parse(src)
except ET.ParseError as err:
    sys.stderr.write(f"error: failed to parse {src}: {err}\n")
    sys.exit(1)

if ANDROID_NS not in prefixes:
    fallback_prefix = "rune_android" if "android" in prefixes.values() else "android"
    ET.register_namespace(fallback_prefix, ANDROID_NS)

root = tree.getroot()
app = root.find("application")
if app is None:
    sys.stderr.write(
        f"error: {src} is missing an <application> element required for --compress-native-libs\n"
    )
    sys.exit(1)

val = app.attrib.get(ATTR)
if val is not None:
    norm = val.strip().lower()
    if norm == "true":
        sys.exit(0)
    if norm == "false":
        sys.stderr.write(
            f'error: {src} explicitly sets android:extractNativeLibs="false", which conflicts with '
            '--compress-native-libs / --compact; remove android:extractNativeLibs="false", '
            'set it to "true", or omit --compress-native-libs\n'
        )
        sys.exit(1)
    sys.stderr.write(
        f'error: {src} explicitly sets android:extractNativeLibs="{val.strip()}", which cannot be '
        'combined with --compress-native-libs / --compact; set it to "true" or omit it\n'
    )
    sys.exit(1)

if dst is not None:
    app.set(ATTR, "true")
    tree.write(dst, encoding="utf-8", xml_declaration=True)
    print(str(dst))
PY
}

if [ "$COMPRESS_NATIVE_LIBS" -eq 1 ]; then
  # Fail fast before compiling Rust if AndroidManifest.xml explicitly disables extraction.
  prepare_manifest_for_compressed_libs "$SRC_MANIFEST" ""
fi

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
if [ -z "$SDK" ] || [ ! -d "$SDK" ]; then
  echo "ANDROID_HOME (or ANDROID_SDK_ROOT) is not set" >&2
  exit 1
fi

NDK="${ANDROID_NDK_LATEST_HOME:-${ANDROID_NDK_HOME:-}}"
if [ -z "$NDK" ] && [ -d "$SDK/ndk" ]; then
  NDK="$(ls -1d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -n 1)"
fi
if [ -z "$NDK" ] || [ ! -d "$NDK" ]; then
  echo "Android NDK not found (set ANDROID_NDK_LATEST_HOME or ANDROID_NDK_HOME)" >&2
  exit 1
fi

PLATFORM_DIR="$(ls -1d "$SDK"/platforms/android-* 2>/dev/null | sort -V | tail -n 1)"
BUILD_TOOLS="$(ls -1d "$SDK"/build-tools/* 2>/dev/null | sort -V | tail -n 1)"
ANDROID_JAR="$PLATFORM_DIR/android.jar"
if [ ! -f "$ANDROID_JAR" ] || [ ! -x "$BUILD_TOOLS/aapt2" ] || [ ! -x "$BUILD_TOOLS/d8" ] || [ ! -x "$BUILD_TOOLS/zipalign" ] || [ ! -x "$BUILD_TOOLS/apksigner" ]; then
  echo "Android SDK platform or build-tools (aapt2, d8, zipalign, apksigner) missing under $SDK" >&2
  exit 1
fi

HOST_OS="$(uname -s)"
case "$HOST_OS" in
  Linux) PREBUILT_CANDIDATES=("linux-x86_64") ;;
  Darwin) PREBUILT_CANDIDATES=("darwin-x86_64" "darwin-aarch64") ;;
  *) echo "unsupported host OS for scripts/android-run.sh: $HOST_OS" >&2; exit 1 ;;
esac

NDK_BIN=""
for candidate in "${PREBUILT_CANDIDATES[@]}"; do
  if [ -d "$NDK/toolchains/llvm/prebuilt/$candidate/bin" ]; then
    NDK_BIN="$NDK/toolchains/llvm/prebuilt/$candidate/bin"
    break
  fi
done
if [ -z "$NDK_BIN" ]; then
  echo "Android NDK LLVM prebuilt bin directory not found under $NDK/toolchains/llvm/prebuilt" >&2
  exit 1
fi

MIN_API="${MIN_API:-26}"
CC_PATH=""
if [ -x "$NDK_BIN/${NDK_CLANG_PREFIX}${MIN_API}-clang" ]; then
  CC_PATH="$NDK_BIN/${NDK_CLANG_PREFIX}${MIN_API}-clang"
else
  BEST_ABOVE_API=""
  BEST_ABOVE_PATH=""
  BEST_BELOW_API=""
  BEST_BELOW_PATH=""
  for candidate in "$NDK_BIN/${NDK_CLANG_PREFIX}"*-clang; do
    [ -x "$candidate" ] || continue
    base="$(basename "$candidate")"
    api="${base#"$NDK_CLANG_PREFIX"}"
    api="${api%-clang}"
    case "$api" in
      ''|*[!0-9]*) continue ;;
    esac
    if [ "$api" -gt "$MIN_API" ]; then
      if [ -z "$BEST_ABOVE_API" ] || [ "$api" -lt "$BEST_ABOVE_API" ]; then
        BEST_ABOVE_API="$api"
        BEST_ABOVE_PATH="$candidate"
      fi
    elif [ "$api" -lt "$MIN_API" ]; then
      if [ -z "$BEST_BELOW_API" ] || [ "$api" -gt "$BEST_BELOW_API" ]; then
        BEST_BELOW_API="$api"
        BEST_BELOW_PATH="$candidate"
      fi
    fi
  done
  if [ -n "$BEST_BELOW_PATH" ]; then
    CC_PATH="$BEST_BELOW_PATH"
  elif [ -n "$BEST_ABOVE_PATH" ]; then
    CC_PATH="$BEST_ABOVE_PATH"
  fi
fi
AR_PATH="$NDK_BIN/llvm-ar"
if [ -z "$CC_PATH" ] || [ ! -x "$CC_PATH" ]; then
  echo "Android NDK clang not found for $ABI (${NDK_CLANG_PREFIX}*-clang) in $NDK_BIN" >&2
  exit 1
fi

TARGET_ENV="${TARGET//-/_}"
TARGET_UPPER="$(printf '%s' "$TARGET_ENV" | tr '[:lower:]' '[:upper:]')"
export "CC_${TARGET_ENV}=$CC_PATH"
export "AR_${TARGET_ENV}=$AR_PATH"
export "CARGO_TARGET_${TARGET_UPPER}_LINKER=$CC_PATH"

PKG="$(awk -F'"' '/^name[[:space:]]*=/{print $2; exit}' "$ROOT/$EXAMPLE_DIR/Cargo.toml")"
LIB_STEM="${PKG//-/_}"

if [ -n "${CARGO_TARGET_DIR+x}" ] && [ -z "$CARGO_TARGET_DIR" ]; then
  unset CARGO_TARGET_DIR
fi

echo "Building $PKG ($TARGET, $PROFILE)..."
if [ "$PROFILE" = "release" ] && [ "$STRIP_MODE" = "none" ]; then
  CARGO_PROFILE_RELEASE_STRIP=none cargo build --manifest-path "$ROOT/Cargo.toml" --target "$TARGET" -p "$PKG" ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
else
  cargo build --manifest-path "$ROOT/Cargo.toml" --target "$TARGET" -p "$PKG" ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"}
fi

# Cargo resolves a relative CARGO_TARGET_DIR against the invocation cwd, not --manifest-path.
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
case "$TARGET_DIR" in
  /*) ;;
  *) TARGET_DIR="${PWD%/}/$TARGET_DIR" ;;
esac
SO_PATH="$TARGET_DIR/$TARGET/$PROFILE/lib${LIB_STEM}.so"
if [ ! -f "$SO_PATH" ]; then
  echo "expected shared library not found: $SO_PATH" >&2
  exit 1
fi

python3 "$ROOT/scripts/check_android_so.py" \
  --so "$SO_PATH" \
  --clang "$CC_PATH" \
  --nm "$NDK_BIN/llvm-nm" \
  --readelf "$NDK_BIN/llvm-readelf" \
  --require-symbol JNI_OnLoad \
  --max-tls-keys 24

OUT="$ROOT/target/android/$PKG/$ABI"
rm -rf "$OUT"
mkdir -p "$OUT/classes" "$OUT/dex" "$OUT/apk/lib/$ABI"

MANIFEST_PATH="$SRC_MANIFEST"
if [ "$COMPRESS_NATIVE_LIBS" -eq 1 ]; then
  STAGED_MANIFEST="$(prepare_manifest_for_compressed_libs "$SRC_MANIFEST" "$OUT/AndroidManifest.xml")"
  if [ -n "$STAGED_MANIFEST" ]; then
    MANIFEST_PATH="$STAGED_MANIFEST"
  fi
fi

AAPT2_LINK_ARGS=(
  link
  -I "$ANDROID_JAR"
  --manifest "$MANIFEST_PATH"
)
if [ "$MINIFY" -eq 1 ]; then
  AAPT2_LINK_ARGS+=(--proguard "$OUT/aapt2-proguard-rules.pro")
fi
AAPT2_LINK_ARGS+=(-o "$OUT/unaligned.apk")

echo "Linking Android manifest..."
"$BUILD_TOOLS/aapt2" "${AAPT2_LINK_ARGS[@]}"

echo "Compiling Kotlin host (dev.rune)..."
kotlinc -cp "$ANDROID_JAR" -jvm-target 11 -d "$OUT/classes.jar" "$ROOT"/crates/rune/android/src/main/java/dev/rune/*.kt

KOTLIN_STDLIB=""
KOTLINC_BIN="$(command -v kotlinc)"
KOTLIN_HOME="$(cd "$(dirname "$KOTLINC_BIN")/.." && pwd)"
if [ -f "$KOTLIN_HOME/lib/kotlin-stdlib.jar" ]; then
  KOTLIN_STDLIB="$KOTLIN_HOME/lib/kotlin-stdlib.jar"
elif [ -f "$KOTLIN_HOME/libexec/lib/kotlin-stdlib.jar" ]; then
  KOTLIN_STDLIB="$KOTLIN_HOME/libexec/lib/kotlin-stdlib.jar"
fi

D8_INPUTS=("$OUT/classes.jar")
if [ -n "$KOTLIN_STDLIB" ]; then
  D8_INPUTS+=("$KOTLIN_STDLIB")
fi

USED_R8=0
if [ "$MINIFY" -eq 1 ]; then
  JAVA_BIN=""
  if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/java" ]; then
    JAVA_BIN="$JAVA_HOME/bin/java"
  elif command -v java >/dev/null 2>&1; then
    JAVA_BIN="$(command -v java)"
  fi
  D8_JAR="$BUILD_TOOLS/lib/d8.jar"
  if [ -n "$JAVA_BIN" ] && [ -f "$D8_JAR" ] && "$JAVA_BIN" -cp "$D8_JAR" com.android.tools.r8.R8 --version >/dev/null 2>&1; then
    R8_PG_ARGS=(
      --pg-conf "$OUT/aapt2-proguard-rules.pro"
      --pg-conf "$ROOT/crates/rune/android/proguard-rules.pro"
    )
    for rule in ${USER_PROGUARD_RULES[@]+"${USER_PROGUARD_RULES[@]}"}; do
      R8_PG_ARGS+=(--pg-conf "$rule")
    done
    echo "Shrinking and dexing bytecode with R8..."
    "$JAVA_BIN" -cp "$D8_JAR" com.android.tools.r8.R8 \
      --release \
      --lib "$ANDROID_JAR" \
      --min-api "$MIN_API" \
      --output "$OUT/dex" \
      "${R8_PG_ARGS[@]}" \
      "${D8_INPUTS[@]}"
    USED_R8=1
  else
    echo "warning: --minify requested, but R8 ($D8_JAR) or java is unavailable; falling back to d8" >&2
  fi
fi

if [ "$USED_R8" -eq 0 ]; then
  "$BUILD_TOOLS/d8" --lib "$ANDROID_JAR" --min-api "$MIN_API" --output "$OUT/dex" "${D8_INPUTS[@]}"
fi

echo "Packaging APK..."
cp "$OUT"/dex/classes*.dex "$OUT/apk/"
STAGED_SO="$OUT/apk/lib/$ABI/lib${LIB_STEM}.so"
OVERSIZED_UNSTRIPPED_SO_BYTES=$((250 * 1024 * 1024))
UNSTRIPPED_SO_BYTES="$(wc -c < "$SO_PATH" | tr -d '[:space:]')"
if [ "$STRIP_MODE" = "none" ]; then
  cp "$SO_PATH" "$STAGED_SO"
else
  STRIP_FLAG="--strip-debug"
  if [ "$STRIP_MODE" = "symbols" ]; then
    STRIP_FLAG="--strip-all"
  fi
  WAS_STRIPPED=0
  LLVM_STRIP="$NDK_BIN/llvm-strip"
  if [ -x "$LLVM_STRIP" ]; then
    if "$LLVM_STRIP" "$STRIP_FLAG" -o "$STAGED_SO" "$SO_PATH" && [ -f "$STAGED_SO" ]; then
      WAS_STRIPPED=1
    else
      rm -f "$STAGED_SO"
      echo "warning: llvm-strip $STRIP_FLAG failed for $SO_PATH; packaging unstripped $SO_PATH" >&2
      cp "$SO_PATH" "$STAGED_SO"
    fi
  else
    echo "warning: llvm-strip not found in $NDK_BIN; packaging unstripped $SO_PATH" >&2
    cp "$SO_PATH" "$STAGED_SO"
  fi
  if [ "$UNSTRIPPED_SO_BYTES" -gt "$OVERSIZED_UNSTRIPPED_SO_BYTES" ]; then
    UNSTRIPPED_MIB="$((UNSTRIPPED_SO_BYTES / (1024 * 1024)))"
    if [ "$WAS_STRIPPED" -eq 1 ]; then
      OVERSIZED_SUMMARY="before stripping (debug symbols were stripped from the packaged APK while the unstripped copy stays in the Cargo target directory for lldb/ndk-stack). To cut Cargo target directory disk usage and link time while keeping app file:line host symbolication"
    else
      OVERSIZED_SUMMARY="and was packaged unstripped because llvm-strip was unavailable or failed. To shrink both the Cargo target directory and the packaged APK while keeping app file:line host symbolication"
    fi
    cat >&2 <<EOF
note: $SO_PATH is ${UNSTRIPPED_MIB} MiB ${OVERSIZED_SUMMARY}, add to Cargo.toml:

[profile.dev]
debug = "line-tables-only"

[profile.dev.package."*"]
debug = false
EOF
  fi
fi

if [ "$COMPRESS_NATIVE_LIBS" -eq 1 ]; then
  # Opt-in compressed release artifact path: deflate DEX and native libraries at maximum
  # compression (requires android:extractNativeLibs="true", staged above if omitted).
  (
    cd "$OUT/apk"
    zip -q -9 "$OUT/unaligned.apk" classes*.dex "lib/$ABI/lib${LIB_STEM}.so"
  )
else
  # Store native libraries uncompressed (-0) so zipalign -P 16 aligns them on 16 KiB page
  # boundaries for Android 16 KiB page-size devices while keeping classes.dex compressed.
  (
    cd "$OUT/apk"
    zip -q "$OUT/unaligned.apk" classes*.dex
    zip -q -0 "$OUT/unaligned.apk" "lib/$ABI/lib${LIB_STEM}.so"
  )
fi

ZIPALIGN_HELP="$("$BUILD_TOOLS/zipalign" 2>&1 || true)"
if ! printf '%s\n' "$ZIPALIGN_HELP" | grep -Eq '(^|[[:space:]])-P([[:space:]]|<)'; then
  echo "error: $BUILD_TOOLS/zipalign does not support -P 16 (16 KiB native library page alignment); install Android SDK Build-Tools 35.0.0 or newer" >&2
  exit 1
fi

"$BUILD_TOOLS/zipalign" -f -P 16 4 "$OUT/unaligned.apk" "$OUT/aligned.apk"
"$BUILD_TOOLS/zipalign" -c -P 16 4 "$OUT/aligned.apk"

KEYSTORE="$OUT/debug.keystore"
keytool -genkeypair -noprompt -keystore "$KEYSTORE" -storepass android -keypass android -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Rune Debug,O=Rune,C=US" >/dev/null 2>&1

APK="$OUT/${PKG}-${ABI}.apk"
"$BUILD_TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android --key-pass pass:android --out "$APK" "$OUT/aligned.apk"
"$BUILD_TOOLS/zipalign" -c -P 16 4 "$APK"

echo "Built APK: $APK"
if [ "$BUILD_ONLY" -eq 1 ]; then
  exit 0
fi

APP_ID="$(awk -F'"' '/package=/{print $2; exit}' "$SRC_MANIFEST")"
echo "Installing and launching $APP_ID..."
adb install -r "$APK"
adb shell am start -n "$APP_ID/dev.rune.RuneActivity"