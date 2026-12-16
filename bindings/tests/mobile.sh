#!/bin/sh
# macOS smoke test. Requires a JDK, Xcode, and the release native library.
set -eu
cd "$(dirname "$0")/../.."
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
jdk="${JAVA_HOME:-$(/usr/libexec/java_home)}"
mkdir -p target/android-classes
javac --release 11 -Xlint:all -Werror -d target/android-classes \
    bindings/android/src/main/java/org/openprox/OpenProx.java \
    bindings/android/src/main/java/org/openprox/Packets.java bindings/tests/MobileGuest.java
cc -Wall -Wextra -Werror -dynamiclib -I"$jdk/include" -I"$jdk/include/darwin" \
    -Ibindings/native bindings/android/src/main/cpp/jni.c -Ltarget/release -lopenprox_native \
    -Wl,-rpath,"$PWD/target/release" -o target/libopenprox_jni.dylib
xcrun swiftc -swift-version 6 -I bindings/native/include bindings/apple/*.swift \
    bindings/tests/MobileHost.swift -Ltarget/release -Xlinker -rpath -Xlinker "$PWD/target/release" -o target/mobile-host
python3 -c 'import subprocess; subprocess.run(["target/mobile-host"], timeout=30, check=True)'
