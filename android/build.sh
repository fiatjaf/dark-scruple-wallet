#!/usr/bin/env bash
# Builds an APK without Gradle: the Rust library, Rune's small Kotlin host, and
# the manifest. Adapted from Rune's scripts/android-run.sh (MIT).
#
# Usage: android/build.sh [--abi arm64-v8a|armeabi-v7a|x86_64]
#
# Needs the Android SDK (build tools 35 or newer, and a platform), NDK 27,
# cmake, kotlinc and a JDK.
#
# Environment variables:
#   ANDROID_HOME      SDK (default: /opt/android-sdk)
#   ANDROID_NDK_HOME  NDK (default: the newest one that works)
#   ANDROID_PLATFORM  Platform, like android-37.0 (default: the newest one)
#   KEYSTORE, KEYSTORE_PASSWORD, KEY_ALIAS
#                     Key to sign with. By default, a debug key is created in
#                     dist/. Android only installs updates that are signed with
#                     the same key, so use your own one for releases, and keep it.
#   DSW_DEFAULT_SERVER
#                     URL of the server that new wallets use
#   DSW_ALLOW_SCREENSHOTS
#                     Set it to build a separate APK, only for tests, that does
#                     not block screenshots, which could show recovery phrases
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ABI=arm64-v8a
while [ "$#" -gt 0 ]; do
  case "$1" in
    --abi) ABI="${2:?--abi needs a value}"; shift 2 ;;
    *) sed -n '2,21p' "$0"; exit 2 ;;
  esac
done
case "$ABI" in
  arm64-v8a) TARGET=aarch64-linux-android; CLANG=aarch64-linux-android26 ;;
  armeabi-v7a) TARGET=armv7-linux-androideabi; CLANG=armv7a-linux-androideabi26 ;;
  x86_64) TARGET=x86_64-linux-android; CLANG=x86_64-linux-android26 ;;
  *) echo "unsupported ABI: $ABI" >&2; exit 2 ;;
esac

SDK="${ANDROID_HOME:-/opt/android-sdk}"
newest() { printf '%s\n' "$@" | sort -V | tail -n 1; }
HOST=toolchains/llvm/prebuilt/linux-x86_64/bin
if [ -z "${ANDROID_NDK_HOME:-}" ]; then
  for ndk in "$SDK"/ndk/*; do
    if "$ndk/$HOST/$CLANG-clang" --version >/dev/null 2>&1; then
      ANDROID_NDK_HOME="$(newest "${ANDROID_NDK_HOME:-}" "$ndk")"
    fi
  done
fi
: "${ANDROID_NDK_HOME:?no working NDK in $SDK/ndk}"
export ANDROID_NDK_HOME ANDROID_NDK_ROOT="$ANDROID_NDK_HOME" ANDROID_NDK="$ANDROID_NDK_HOME"
BIN="$ANDROID_NDK_HOME/$HOST"
TOOLS="$(newest "$SDK"/build-tools/*)"
PLATFORM="${ANDROID_PLATFORM:-$(basename "$(newest "$SDK"/platforms/*)")}"
JAR="$SDK/platforms/$PLATFORM/android.jar"

ENV="${TARGET//-/_}"
export "CC_$ENV=$BIN/$CLANG-clang" "CXX_$ENV=$BIN/$CLANG-clang++" "AR_$ENV=$BIN/llvm-ar"
export "CARGO_TARGET_${ENV^^}_LINKER=$BIN/$CLANG-clang"
# RandomX is written in C++, whose library phones do not have, so link it
# statically. Pages have 16 KiB on newer phones.
FLAGS=(-Wl,--no-undefined -Wl,--as-needed -Wl,-z,max-page-size=16384 -lc++_static -lc++abi)
export "CARGO_TARGET_${ENV^^}_RUSTFLAGS=${FLAGS[*]/#/-Clink-arg=}"

cd "$ROOT"
cargo build --release --locked --lib -p dark_scruple_wallet --target "$TARGET"
METADATA="$(cargo metadata --format-version 1 --locked --filter-platform "$TARGET")"
json() { python3 -c "import json,sys; m=json.load(sys.stdin); print($1)" <<<"$METADATA"; }
LIB="$(json 'm["target_directory"]')/$TARGET/release/libdark_scruple_wallet.so"
RUNE="$(dirname "$(json '[p["manifest_path"] for p in m["packages"] if p["name"]=="rune"][0]')")"

if "$BIN/llvm-readelf" -d "$LIB" | grep -E 'NEEDED.*c\+\+_shared'; then
  echo "error: the library depends on a C++ library that phones do not have" >&2
  exit 1
fi

OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
mkdir -p "$OUT/dex" "$OUT/apk/lib/$ABI" dist
"$TOOLS/aapt2" compile --dir android/res -o "$OUT/res.zip"
"$TOOLS/aapt2" link -I "$JAR" --manifest android/AndroidManifest.xml \
  --auto-add-overlay -o "$OUT/unaligned.apk" "$OUT/res.zip"
kotlinc -cp "$JAR" -jvm-target 11 -d "$OUT/classes.jar" \
  "$RUNE"/android/src/main/java/dev/rune/*.kt android/src/*.kt
KOTLIN="$(cd "$(dirname "$(readlink -f "$(command -v kotlinc)")")/.." && pwd)"
STDLIB="$(find "$KOTLIN" -name kotlin-stdlib.jar | head -n 1)"
"$TOOLS/d8" --release --lib "$JAR" --min-api 26 --output "$OUT/dex" \
  "$OUT/classes.jar" "${STDLIB:?kotlin-stdlib.jar not found}"
cp "$OUT"/dex/classes*.dex "$OUT/apk/"
"$BIN/llvm-strip" --strip-all -o "$OUT/apk/lib/$ABI/libdark_scruple_wallet.so" "$LIB"
(cd "$OUT/apk" && zip -q ../unaligned.apk classes*.dex && zip -q -0 ../unaligned.apk "lib/$ABI"/*.so)
"$TOOLS/zipalign" -f -P 16 4 "$OUT/unaligned.apk" "$OUT/aligned.apk"

if [ -z "${KEYSTORE:-}" ]; then
  KEYSTORE=dist/debug.keystore KEYSTORE_PASSWORD=android KEY_ALIAS=debug
  if [ ! -f "$KEYSTORE" ]; then
    keytool -genkeypair -noprompt -keystore "$KEYSTORE" -storepass android \
      -alias debug -keyalg RSA -keysize 2048 -validity 10000 \
      -dname "CN=Dark Scruple Debug" >/dev/null 2>&1
  fi
fi
export KEYSTORE_PASSWORD
APK="dist/dark-scruple-wallet-$ABI${DSW_ALLOW_SCREENSHOTS+-screenshots}.apk"
"$TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass env:KEYSTORE_PASSWORD \
  --ks-key-alias "${KEY_ALIAS:?set KEY_ALIAS}" --out "$APK" "$OUT/aligned.apk"
rm -f "$APK.idsig"
"$TOOLS/apksigner" verify "$APK"
echo "Built $APK"
