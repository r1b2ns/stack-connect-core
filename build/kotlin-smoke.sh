#!/usr/bin/env bash
# Host cross-FFI smoke of the Kotlin bindings: loads the native library on this
# machine's JVM and drives it from Kotlin (sync and async calls, callbacks,
# errors, encrypted files). See bindings/kotlin/src/jvmTest.
set -euo pipefail

cd "$(dirname "$0")/.."

./build/gen-kotlin.sh
./build/build-jvm-uniffi.sh

cd bindings/kotlin
# --rerun: a new native library alone must run the tests again.
./gradlew --console=plain jvmTest --rerun
