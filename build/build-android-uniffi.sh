#!/usr/bin/env bash
# Builds libstack_core.so with the UniFFI surface only (no `frb` feature) for
# Android, into the jniLibs of bindings/kotlin, which packages them in the AAR.
#
# Not to be confused with build/build-android.sh, which builds the
# flutter_rust_bridge library for the Flutter app.
set -euo pipefail

cd "$(dirname "$0")/.."

# --- Configuration -----------------------------------------------------------

# "<ABI> <Rust target> <minimum page alignment of the LOAD segments>". Google
# Play requires 16 KB pages (0x4000) on the 64-bit ABIs.
ABIS=(
  "arm64-v8a aarch64-linux-android 0x4000"
  "armeabi-v7a armv7-linux-androideabi 0x1000"
  "x86_64 x86_64-linux-android 0x4000"
)

JNI_LIBS="bindings/kotlin/src/androidMain/jniLibs"

# The minSdk of bindings/kotlin/build.gradle.kts.
API_LEVEL="26"

# From NDK r28 on, the linker aligns to 16 KB by default.
NDK_VERSION="28.2.13676358"

# --- Toolchain detection -----------------------------------------------------

export PATH="$HOME/.cargo/bin:$PATH"

: "${ANDROID_HOME:=${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
export ANDROID_HOME
: "${ANDROID_NDK_HOME:=$ANDROID_HOME/ndk/$NDK_VERSION}"
export ANDROID_NDK_HOME

if [[ ! -d "$ANDROID_NDK_HOME" ]]; then
  echo "error: Android NDK not found. Install ndk;$NDK_VERSION or set ANDROID_NDK_HOME." >&2
  exit 1
fi
if ! command -v cargo-ndk >/dev/null 2>&1; then
  echo "error: cargo-ndk not found. Run: cargo install cargo-ndk --version 4.1.2 --locked" >&2
  exit 1
fi
READELF="$(echo "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin/llvm-readelf)"

echo "==> ANDROID_NDK_HOME=$ANDROID_NDK_HOME"

# --- Build -------------------------------------------------------------------

NDK_ARGS=()
RUST_TARGETS=()
for entry in "${ABIS[@]}"; do
  read -r abi triple _ <<<"$entry"
  NDK_ARGS+=(-t "$abi")
  RUST_TARGETS+=("$triple")
done
rustup target add "${RUST_TARGETS[@]}" >/dev/null 2>&1

rm -rf "$JNI_LIBS"
mkdir -p "$JNI_LIBS"
cargo ndk --platform "$API_LEVEL" "${NDK_ARGS[@]}" -o "$JNI_LIBS" \
  build --release -p stack_core

# --- Verify ------------------------------------------------------------------

echo "==> Produced:"
for entry in "${ABIS[@]}"; do
  read -r abi _ min_align <<<"$entry"
  so="$JNI_LIBS/$abi/libstack_core.so"
  if [[ ! -f "$so" ]]; then
    echo "error: expected $so was not produced" >&2
    exit 1
  fi

  aligns="$("$READELF" -lW "$so" | awk '$1 == "LOAD" { print $NF }' | sort -u)"
  if [[ -z "$aligns" ]]; then
    echo "error: could not read the LOAD segments of $so" >&2
    exit 1
  fi
  for align in $aligns; do
    if ((align < min_align)); then
      echo "error: $so has a LOAD segment aligned to $align, below $min_align" >&2
      exit 1
    fi
  done

  # `case` rather than a pipe: a pipe into `grep -q` fails under pipefail.
  symbols="$("$READELF" --dyn-syms -W "$so")"
  case "$symbols" in
    *frb_get_rust_content_hash*)
      echo "error: $so was built with the frb feature" >&2
      exit 1 ;;
  esac
  case "$symbols" in
    *uniffi_stack_core_fn_func_connect*) ;;
    *)
      echo "error: $so does not export the UniFFI surface" >&2
      exit 1 ;;
  esac

  printf '    %s (%s, LOAD align %s)\n' "$so" "$(du -h "$so" | cut -f1)" "${aligns//$'\n'/ }"
done
