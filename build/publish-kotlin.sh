#!/usr/bin/env bash
# Builds the Kotlin bindings and their natives, then publishes them to the local
# Maven directory build/maven as
#   io.github.r1b2ns.stackconnect:stack-core:<stackCoreVersion>
# (plus stack-core-android, the AAR, and stack-core-jvm, the jar). The version
# is in bindings/kotlin/gradle.properties. See the README's *Kotlin* section.
#
# The jar holds the native of this machine and any other found in
# bindings/kotlin/src/jvmMain/resources.
set -euo pipefail

cd "$(dirname "$0")/.."

./build/gen-kotlin.sh
./build/build-android-uniffi.sh
./build/build-jvm-uniffi.sh

echo "==> Publishing"
(cd bindings/kotlin && ./gradlew --console=plain publishAllPublicationsToLocalRepository)

echo "==> Published in build/maven:"
find build/maven \( -name '*.aar' -o -name '*.jar' \) ! -name '*-sources.jar' -exec du -h {} +
