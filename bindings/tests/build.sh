#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
(cd bindings/go && go build -o ../../target/guest-go ../tests/guest.go)
"${CXX:-c++}" -std=c++17 -Wall -Wextra -Werror -Ibindings/cpp \
  bindings/tests/guest.cpp -Ltarget/release -lopenprox_native \
  -Wl,-rpath,"$PWD/target/release" -o target/guest-cpp
