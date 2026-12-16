#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
: "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to your Android NDK installation}"
cargo ndk -t arm64-v8a -t x86_64 --platform 29 -o bindings/android/build/rust \
    build --locked --release -p openprox-native ${OPENPROX_FEATURES:+--features "$OPENPROX_FEATURES"}
gradle -p bindings/android assembleRelease
