#!/usr/bin/env bash
# Build the native JNI library for both Android ABIs using cargo-zigbuild.
#
# Usage:
#   ./android-jni/build-android.sh            # github flavor (full build)
#   FLAVOR=fdroid ./android-jni/build-android.sh
#
# Targets:
#   * armv7-linux-androideabi  (armeabi-v7a, API 19)
#   * aarch64-linux-android    (arm64-v8a)
#
# cargo-zigbuild bundles zig as the Android C/C++ linker/cc for Android targets, so no
# Android NDK toolchain is required.

set -euo pipefail
cd "$(dirname "$0")/.."

FLAVOR="${FLAVOR:-github}"
TARGETS=(armv7-linux-androideabi aarch64-linux-android)

# Each triple needs its own `--target` flag (cargo's --target takes one value).
TARGET_ARGS=()
for target in "${TARGETS[@]}"; do
    TARGET_ARGS+=(--target "$target")
done

if [ "$FLAVOR" = "fdroid" ]; then
    # F-Droid builds disable binary self-update in `core` at compile time.
    echo "==> building core with --features fdroid"
    cargo zigbuild --release -p core --features fdroid "${TARGET_ARGS[@]}"
else
    cargo zigbuild --release -p core "${TARGET_ARGS[@]}"
fi

echo "==> building android-jni"
cargo zigbuild --release -p android-jni "${TARGET_ARGS[@]}"

echo "==> artifacts"
for target in "${TARGETS[@]}"; do
    abi="${target/aarch64-linux-android/arm64-v8a}"
    abi="${abi/armv7-linux-androideabi/armeabi-v7a}"
    src="target/$target/release/libmyproxy_android.so"
    if [ -f "$src" ]; then
        echo "  $abi <- $src"
    else
        echo "  $abi: MISSING ($src)"
    fi
done
