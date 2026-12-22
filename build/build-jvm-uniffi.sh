#!/usr/bin/env bash
# Builds the desktop library with the UniFFI surface only (no `frb` feature) for
# one platform, into the resources of bindings/kotlin, which packages every
# platform found there in the JVM jar.
#
# Usage: build/build-jvm-uniffi.sh [macos|linux|windows]   (default: this host)
#
# Each platform builds on itself: there is no cross-linker setup here. To ship
# one jar for all of them, run this on a machine of each platform and gather the
# folders of bindings/kotlin/src/jvmMain/resources before publishing. A Linux
# library needs at least the glibc of the machine that built it.
#
# Not to be confused with build/build-desktop.sh, which builds the
# flutter_rust_bridge library for the Flutter app.
set -euo pipefail

cd "$(dirname "$0")/.."

export PATH="$HOME/.cargo/bin:$PATH"

case "$(uname -s)" in
  Darwin)                   HOST_PLATFORM="macos" ;;
  MINGW* | MSYS* | CYGWIN*) HOST_PLATFORM="windows" ;;
  *)                        HOST_PLATFORM="linux" ;;
esac

# JNA looks a library up in the classpath folder "<os>-<arch>".
PLATFORM="${1:-$HOST_PLATFORM}"
case "$PLATFORM" in
  macos)   TRIPLE="aarch64-apple-darwin";     JNA_DIR="darwin-aarch64"; LIB_FILE="libstack_core.dylib" ;;
  linux)   TRIPLE="x86_64-unknown-linux-gnu"; JNA_DIR="linux-x86-64";   LIB_FILE="libstack_core.so" ;;
  windows) TRIPLE="x86_64-pc-windows-msvc";   JNA_DIR="win32-x86-64";   LIB_FILE="stack_core.dll" ;;
  *)
    echo "usage: $0 [macos|linux|windows]" >&2
    exit 2 ;;
esac

HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
if [[ "$HOST_TRIPLE" == "$TRIPLE" ]]; then
  # Without --target, so target/<triple>/release keeps the frb-enabled library
  # that build/build-desktop.sh writes there.
  cargo build --release -p stack_core
  ARTIFACT="target/release/$LIB_FILE"
else
  rustup target add "$TRIPLE" >/dev/null 2>&1
  cargo build --release -p stack_core --target "$TRIPLE"
  ARTIFACT="target/$TRIPLE/release/$LIB_FILE"
fi

DEST="bindings/kotlin/src/jvmMain/resources/$JNA_DIR"
mkdir -p "$DEST"
cp "$ARTIFACT" "$DEST/"
echo "==> Produced: $DEST/$LIB_FILE ($(du -h "$DEST/$LIB_FILE" | cut -f1))"
