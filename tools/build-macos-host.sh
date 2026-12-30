#!/usr/bin/env bash
# Mac lab build. Default to the current CPU. The default Flutter sandbox target is
# left intact. The explicit host copy uses local ad-hoc signing and requires
# interactive Screen Recording and Accessibility consent on the Mac.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(uname -s)" != Darwin ]]; then
  echo "Run on the target Mac with Xcode, Rust and Flutter installed." >&2
  exit 2
fi
arch="${YQDESK_MAC_ARCH:-$(uname -m)}"
case "$arch" in
  arm64) target=aarch64-apple-darwin ;;
  x86_64) target=x86_64-apple-darwin ;;
  *) echo "Unsupported Mac architecture" >&2; exit 2 ;;
esac
export MACOSX_DEPLOYMENT_TARGET=12.0
export CMAKE_POLICY_VERSION_MINIMUM=3.5
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --release -p yq-ffi --target "$target"
(
  cd app_flutter
  flutter pub get
  flutter build macos --release --no-pub
)
mkdir -p dist
out="$(mktemp -d "$PWD/dist/mac-host-XXXXXX")"
app="$out/YQdesk.app"
ditto "app_flutter/build/macos/Build/Products/Release/yqdesk_flutter.app" "$app"
plist="$app/Contents/Info.plist"
plutil -insert YQDesktopControl -bool true "$plist"
install -m 644 LICENSE "$app/Contents/Resources/YQdesk-LICENSE.txt"
exe="$(plutil -extract CFBundleExecutable raw -o - "$plist")"
lib="$app/Contents/Frameworks/libyq_ffi.dylib"
install -m 755 "$CARGO_TARGET_DIR/$target/release/libyq_ffi.dylib" "$lib"
# Check the Dart AOT, Flutter engine and launcher as well as the Rust host.
for binary in "$lib" "$app/Contents/MacOS/$exe" \
  "$app/Contents/Frameworks/App.framework/App" \
  "$app/Contents/Frameworks/FlutterMacOS.framework/FlutterMacOS"; do
  lipo "$binary" -verify_arch "${arch}"
done
nm -gU "$lib" > "$out/exports.txt"
grep -E '[[:space:]]_yq_ffi_init$' "$out/exports.txt"
codesign --force --sign - --timestamp=none "$lib"
# Only package explicitly supplied native tools. Never copy a room config,
# lease or private key from a configured Mac.
if [[ -n "${YQDESK_MAC_GNB_DIR:-}" ]]; then
  for name in gnb gnb_ctl; do
    src="$YQDESK_MAC_GNB_DIR/$name"
    [[ -f "$src" && ! -L "$src" && -x "$src" ]] || {
      echo "Missing regular executable $src" >&2
      exit 1
    }
    lipo "$src" -verify_arch "${arch}"
    dst="$app/Contents/MacOS/$name"
    install -m 755 "$src" "$dst"
    codesign --force --sign - --timestamp=none "$dst"
    codesign --verify --strict "$dst"
  done
else
  echo "No Mac GNB tools supplied. This lab build can only use LAN." >&2
fi
codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict --verbose=2 "$app"
codesign --display --entitlements - "$app" > "$out/entitlements.plist"
if grep -q 'com.apple.security.app-sandbox' "$out/entitlements.plist"; then
  echo "Unexpected sandbox in the direct host copy" >&2
  exit 1
fi
ditto -c -k --sequesterRsrc --keepParent "$app" "$out/YQdesk-macos-${arch}.zip"
(
  cd "$out"
  archive="YQdesk-macos-${arch}.zip"
  # Check the actual archive, including the native library and code signature.
  unzip -tq "$archive"
  unzip -Z1 "$archive" > entries.txt
  grep -Fxq 'YQdesk.app/Contents/Frameworks/libyq_ffi.dylib' entries.txt
  grep -Fxq 'YQdesk.app/Contents/Resources/YQdesk-LICENSE.txt' entries.txt
  if grep -Eiq '(^|/)([^/]*gnb[^/]*/(src|libs|conf)/|[^/]*gnb[^/]*\.(c|h|cpp|hpp)$|[^/]*\.(zip|key|pem|p12|pfx|conf)$)' entries.txt; then
    echo "Private or source material in the Mac payload" >&2
    exit 1
  fi
  shasum -a 256 "$archive" | tee SHA256SUMS.txt
  shasum -a 256 -c SHA256SUMS.txt
)
