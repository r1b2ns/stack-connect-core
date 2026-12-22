#!/usr/bin/env bash
# Generates the Kotlin bindings from the built library (UniFFI library mode).
#
# One generated source serves both artifacts of bindings/kotlin (the Android AAR
# and the desktop JVM jar), so the app sees one API from commonMain.
set -euo pipefail

cd "$(dirname "$0")/.."

OUT="build/generated/kotlin"
PKG_SRC="bindings/kotlin/src/generated/kotlin"

export PATH="$HOME/.cargo/bin:$PATH"

case "$(uname -s)" in
  Darwin)                  LIB_FILE="libstack_core.dylib" ;;
  MINGW* | MSYS* | CYGWIN*) LIB_FILE="stack_core.dll" ;;
  *)                       LIB_FILE="libstack_core.so" ;;
esac

# The debug profile, unlike gen-swift.sh: bindgen reads the metadata from the
# library's symbol table, and `strip = true` of the release profile removes it
# from an ELF file. The generated code does not depend on the profile.
cargo build -p stack_core --features cli

rm -rf "$OUT"
cargo run -p stack_core --features cli --bin uniffi-bindgen -- generate \
  --library "target/debug/${LIB_FILE}" \
  --language kotlin \
  --no-format \
  --out-dir "$OUT"

KT="$OUT/io/github/r1b2ns/stackcore/stack_core.kt"

# An error field called `message` clashes with Throwable.message and does not
# compile. Rename it to `detail` in every exception and in its converter.
# UniFFI's own `[bindings.kotlin.rename]` cannot do it: 0.31.1 looks renames up
# by crate name, but the metadata of a type in a submodule carries its full
# module path (`stack_core::error`), so the entry never matches.
perl -0pi -e '
  s{(\n    class \w+\()([^)]*?)(\) : \w+Exception\(\) \{\s*override val message\s*get\(\) = )("[^\n]*")}{
    my ($head, $fields, $middle, $text) = ($1, $2, $3, $4);
    $fields =~ s/val `message`:/val `detail`:/;
    $text =~ s/message=\$\{ `message` \}/detail=\${ `detail` }/;
    "$head$fields$middle$text"
  }ge;
  s{(public object \w+\s*:\s*FfiConverterRustBuffer<\w+Exception> \{)(.*?)(\n\})}{
    my ($head, $body, $tail) = ($1, $2, $3);
    $body =~ s/value\.`message`/value.`detail`/g;
    "$head$body$tail"
  }gse;
' "$KT"

if perl -0ne 'exit 1 if /val `message`:[^)]*\) : \w+Exception\(\)/' "$KT"; then :; else
  echo "error: an exception still declares a \`message\` field; fix the rename in build/gen-kotlin.sh" >&2
  exit 1
fi

# Mirror the generated wrapper into the Gradle module.
rm -rf "$PKG_SRC"
mkdir -p "$PKG_SRC"
cp -R "$OUT/." "$PKG_SRC/"

echo "Kotlin bindings written to $OUT (mirrored to $PKG_SRC)"
