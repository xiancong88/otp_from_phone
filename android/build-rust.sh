#!/usr/bin/env bash
# Builds libotp_from_phone_ffi.so for Android and generates the Kotlin bindings.
# Prereqs: rustup, `rustup target add aarch64-linux-android`, `cargo install cargo-ndk`,
#          ANDROID_NDK_HOME set (Android Studio -> SDK Manager -> NDK).
set -euo pipefail
cd "$(dirname "$0")/.."

# Outputs from before the rename (otpble), which would otherwise be built in twice.
rm -rf android/app/src/main/java/uniffi/otpble_ffi android/app/src/main/jniLibs/*/libotpble_ffi.so

# 1. The native library for the phone (arm64 covers every current device; add -t armeabi-v7a if needed)
cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build --release -p otp_from_phone_ffi

# 2. A host build of the same crate, only so bindgen can read the interface metadata from it
cargo build -p otp_from_phone_ffi
case "$(uname -s)" in
  Darwin) LIB=target/debug/libotp_from_phone_ffi.dylib ;;
  MINGW*|MSYS*|CYGWIN*) LIB=target/debug/otp_from_phone_ffi.dll ;;
  *) LIB=target/debug/libotp_from_phone_ffi.so ;;
esac

# 3. Kotlin bindings -> package uniffi.otp_from_phone_ffi
(cd tools/uniffi-bindgen && cargo run --release -- generate \
    --library "../../$LIB" --language kotlin \
    --out-dir ../../android/app/src/main/java)

echo "ok: jniLibs + android/app/src/main/java/uniffi/otp_from_phone_ffi/otp_from_phone_ffi.kt"
