#!/usr/bin/env bash
# Native-architecture Mac lab build. The default Flutter sandbox target is
# left intact. The explicit host copy uses local ad-hoc signing and requires
# interactive Screen Recording and Accessibility consent on the Mac.
# Controller input is independent of those host permissions. Enable it only
# for a control test build with YQ_MAC_CONTROL=true.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(uname -s)" != Darwin ]]; then
  echo "Run on the target Mac with Xcode, Rust and Flutter installed." >&2
  exit 2
fi
# The Mac kit ships the pinned source ZIP next to the extracted checkout.
# Its builder verifies the archive and calls this script again with the tools.
inputs="../gnb-1.7.0-mac-build-inputs.zip"
if [[ -z "${YQDESK_MAC_GNB_DIR:-}" && ( -e "$inputs" || -L "$inputs" || -f ../CODEX-MAC.md ) ]]; then
  if [[ ! -f "$inputs" || -L "$inputs" ]]; then
    echo "Missing regular Mac kit input: $inputs" >&2
    exit 1
  fi
  exec python3 -B tools/build_macos_gnb_host.py "$inputs"
fi
arch="$(uname -m)"
case "$arch" in
  arm64) target=aarch64-apple-darwin ;;
  x86_64) target=x86_64-apple-darwin ;;
  *) echo "Unsupported Mac architecture" >&2; exit 2 ;;
esac
if ! type -P flutter >/dev/null && [[ -n "${FLUTTER_ROOT:-}" ]] &&
    type -P -- "$FLUTTER_ROOT/bin/flutter" >/dev/null; then
  export PATH="$PATH:$FLUTTER_ROOT/bin"
fi
# Cargo can also provide CMake through its own config, so keep this advisory.
cmake_bin="$(printenv "CMAKE_$target" || printenv "CMAKE_${target//-/_}" ||
  printf '%s' "${HOST_CMAKE-${TARGET_CMAKE-${CMAKE-cmake}}}")"
if ! type -P -- "$cmake_bin" >/dev/null; then
  echo "warning: opusic-sys cannot find '$cmake_bin'. Set CMAKE to the absolute CMake executable path or add its directory to PATH." >&2
fi
export MACOSX_DEPLOYMENT_TARGET=12.0
export CMAKE_POLICY_VERSION_MINIMUM=3.5
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --release -p yq-ffi --target "$target"
(
  cd app_flutter
  flutter pub get
  if [[ "${YQ_MAC_CONTROL:-}" == true ]]; then
    flutter build macos --release --no-pub --dart-define=YQ_MAC_CONTROL=true
  else
    flutter build macos --release --no-pub --dart-define=YQ_MAC_CONTROL=false
  fi
)
mkdir -p dist
out="$(mktemp -d "$PWD/dist/mac-host-XXXXXX")"
app="$out/YQdesk.app"
ditto "app_flutter/build/macos/Build/Products/Release/yqdesk_flutter.app" "$app"
plist="$app/Contents/Info.plist"
plutil -insert YQDesktopControl -bool true "$plist"
exe="$(plutil -extract CFBundleExecutable raw -o - "$plist")"
lib="$app/Contents/Frameworks/libyq_ffi.dylib"
# Dart and the Runner search MacOS/ before Frameworks/. A stale copy in the
# first directory would shadow the newly built library and its frame slot.
for candidate in "$app/Contents/MacOS/libyq_ffi.dylib" "$lib"; do
  if [[ -e "$candidate" || -L "$candidate" ]]; then
    echo "Unexpected libyq_ffi.dylib in Flutter output: $candidate" >&2
    exit 1
  fi
done
install -m 755 "$CARGO_TARGET_DIR/$target/release/libyq_ffi.dylib" "$lib"
for binary in "$lib" "$app/Contents/MacOS/$exe"; do
  lipo "$binary" -verify_arch "$arch"
done
nm -gU "$lib" > "$out/exports.txt"
for symbol in yq_ffi_init yq_ffi_mac_set_frame_callback yq_ffi_mac_copy_pixel_buffer; do
  grep -E "[[:space:]]_${symbol}$" "$out/exports.txt" || {
    echo "Missing macOS FFI export: $symbol" >&2
    exit 1
  }
done
codesign --force --sign - --timestamp=none "$lib"
# Exercise the same two opens as Dart and MacVideoSource on the signed image.
# Resolve symbols without starting a host, a connection or screen capture.
xcrun --sdk macosx clang -arch "$arch" -x c - -o "$out/check-loader" <<'C'
#include <dlfcn.h>
#include <stdio.h>
int main(int argc, char **argv) {
    if (argc != 2) return 2;
    void *dart = dlopen(argv[1], RTLD_LAZY | RTLD_LOCAL);
    if (!dart) { fprintf(stderr, "%s\n", dlerror()); return 1; }
    void *runner = dlopen(argv[1], RTLD_NOLOAD | RTLD_LAZY | RTLD_LOCAL);
    if (!runner) { fprintf(stderr, "%s\n", dlerror()); return 1; }
    const char *symbols[] = {"yq_ffi_init", "yq_ffi_mac_set_frame_callback",
                             "yq_ffi_mac_copy_pixel_buffer", NULL};
    for (int i = 0; symbols[i]; ++i) {
        void *address = dlsym(dart, symbols[i]);
        if (!address || address != dlsym(runner, symbols[i])) {
            fprintf(stderr, "Dart and Runner disagree on %s\n", symbols[i]);
            return 1;
        }
    }
    dlclose(runner);
    dlclose(dart);
    return 0;
}
C
"$out/check-loader" "$lib"
rm -f "$out/check-loader"
# Only package explicitly supplied native tools. Never copy a room config,
# lease or private key from a configured Mac.
for name in gnb gnb_ctl; do
  dst="$app/Contents/MacOS/$name"
  if [[ -e "$dst" || -L "$dst" ]]; then
    echo "Unexpected pre-existing $name in Flutter output" >&2
    exit 1
  fi
done
if [[ -n "${YQDESK_MAC_GNB_DIR:-}" ]]; then
  # Catch AppleScript syntax errors before shipping a bundle. This never runs the authorization.
  /usr/bin/osacompile -o "$out/utun.scpt" crates/yq-ffi/src/macos_utun.applescript
  rm -f "$out/utun.scpt"
  for name in gnb gnb_ctl; do
    src="$YQDESK_MAC_GNB_DIR/$name"
    [[ -f "$src" && ! -L "$src" && -x "$src" ]] || {
      echo "Missing regular executable $src" >&2
      exit 1
    }
    dst="$app/Contents/MacOS/$name"
    # Inspect and ship only the native slice. A banner from another
    # architecture in a universal binary cannot satisfy the version check.
    if [[ "$(lipo -archs "$src")" == "$arch" ]]; then
      install -m 755 "$src" "$dst"
    else
      lipo "$src" -thin "$arch" -output "$dst"
      chmod 755 "$dst"
    fi
    lipo "$dst" -verify_arch "$arch"
  done
  python3 -B tools/check_macos_gnb.py "$app/Contents/MacOS"
  for name in gnb gnb_ctl; do
    dst="$app/Contents/MacOS/$name"
    codesign --force --sign - --timestamp=none "$dst"
    codesign --verify --strict "$dst"
  done
else
  echo "LAN only. For GNB, run python3 tools/build_macos_gnb_host.py /path/to/gnb_1.7.0.zip" >&2
fi
codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict --verbose=2 "$app"
codesign --display --entitlements - "$app" > "$out/entitlements.plist"
if grep -q 'com.apple.security.app-sandbox' "$out/entitlements.plist"; then
  echo "Unexpected sandbox in the direct host copy" >&2
  exit 1
fi
ditto -c -k --sequesterRsrc --keepParent "$app" "$out/YQdesk-macos-$arch.zip"
shasum -a 256 "$out"/*.zip
