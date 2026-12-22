# stack_core task runner. Run `just` to list recipes.

# Show available recipes (default).
default:
    @just --list

# Build the workspace (debug). Pass `--release` etc. via ARGS, e.g. `just build --release`.
build *ARGS:
    cargo build {{ARGS}}

# Build the StackCoreRust.xcframework + Swift bindings for iOS (device + simulator).
build-xcframework:
    ./build/build-xcframework.sh

# Build libstack_core.so (FRB) for Android into stack_mobile's jniLibs in the sibling
# stack-connect-flutter repo (override the output dir with JNI_LIBS=/path/to/jniLibs).
build-android:
    ./build/build-android.sh

# Build the FRB desktop cdylib for stack_desktop (default windows; pass linux or a triple).
build-desktop *ARGS:
    ./build/build-desktop.sh {{ARGS}}

# Build the Kotlin bindings (Android AAR + JVM jar) and publish them to build/maven.
publish-kotlin:
    ./build/publish-kotlin.sh

# Load the library on this machine's JVM and drive it through the Kotlin bindings.
kotlin-smoke:
    ./build/kotlin-smoke.sh

# Regenerate the Dart (flutter_rust_bridge) binding into bindings/dart/stack_core_rust.
gen-dart:
    ./build/gen-dart.sh

# Run all tests (lib + facade smoke).
test *ARGS:
    cargo test -p stack_core {{ARGS}}

# Provisioning runs in both modes (spaceship's proxy form on services-account with a session).
# Skipped: what is API-key only (Analytics Reports, renaming and deleting a bundle id:
# Unsupported with a session), the 401 mapping (SessionExpired with a session) and the
# bearer trace.
# Replay the App Store Connect client tests with an Apple ID web session instead of an API key.
test-session-mode:
    STACK_CORE_TEST_APPSTORE_AUTH=session cargo test -p stack_core providers::appstore::client -- \
      --skip analytics --skip update_bundle_id --skip delete_bundle_id \
      --skip validate_errors_on_401 --skip debug_logger_traces_get_request_and_response

# Remove build artifacts: cargo target/ plus the generated Swift and Kotlin bindings and natives.
clean:
    cargo clean
    rm -rf build/generated build/maven bindings/swift/StackCoreRust.xcframework
    rm -rf bindings/kotlin/build bindings/kotlin/src/generated bindings/kotlin/src/androidMain/jniLibs bindings/kotlin/src/jvmMain/resources
