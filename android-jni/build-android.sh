#!/usr/bin/env bash
# Build the native JNI library for both Android ABIs using cargo-ndk.
#
# Usage:
#   ./android-jni/build-android.sh            # github flavor (full build)
#   FLAVOR=fdroid ./android-jni/build-android.sh
#
# Targets:
#   * armeabi-v7a (armv7-linux-androideabi, API 21)
#   * arm64-v8a   (aarch64-linux-android, API 21)
#
# Uses the Android NDK via cargo-ndk (`ANDROID_NDK_HOME`); no zig toolchain is
# required.

set -euo pipefail
cd "$(dirname "$0")/.."

FLAVOR="${FLAVOR:-github}"
OUT_DIR="app-android/app/src/main/jniLibs"
mkdir -p "$OUT_DIR/armeabi-v7a" "$OUT_DIR/arm64-v8a"

if [ "$FLAVOR" = "fdroid" ]; then
    # F-Droid builds disable binary self-update in `core` at compile time.
    echo "==> building android-jni with --features fdroid (API 21, armeabi-v7a + arm64-v8a)"
    cargo ndk -t armeabi-v7a -t arm64-v8a -P 21 -o "$OUT_DIR" \
        build --release -p android-jni --features fdroid
else
    echo "==> building android-jni (API 21, armeabi-v7a + arm64-v8a)"
    cargo ndk -t armeabi-v7a -t arm64-v8a -P 21 -o "$OUT_DIR" \
        build --release -p android-jni
fi

echo "==> artifacts"
for abi in armeabi-v7a arm64-v8a; do
    src="$OUT_DIR/$abi/libmyproxy_android.so"
    if [ -f "$src" ]; then
        echo "  $abi <- $src"
    else
        echo "  $abi: MISSING ($src)"
    fi
done
